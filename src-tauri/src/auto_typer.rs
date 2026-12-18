//! Auto Typer - CDP-based Discord chat typing with scheduler
//!
//! Implements a word scheduler with phases: sending1 -> waiting -> sending2 -> stopped
//! Sends random words from a catalog at random intervals within configured min/max delay.

use crate::cdp_client::{execute_js_via_primary_discord_target, get_primary_discord_target};
use crate::models::{AutoTyperConfig, AutoTyperPhase, AutoTyperStatus};
use crate::logger::{log, LogCategory, LogLevel};
use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant};
use tauri::Emitter;
use rand::{Rng, RngExt, SeedableRng, rngs::SmallRng};
use tokio::sync::{Mutex, RwLock};

/// Auto Typer state manager
pub struct AutoTyperManager {
    config: Arc<RwLock<Option<AutoTyperConfig>>>,
    status: Arc<RwLock<AutoTyperStatus>>,
    task_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    cancel_flag: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    words_typed: Arc<AtomicU32>,
    phase_started_at: Arc<AtomicU64>,
    phase_ends_at: Arc<AtomicU64>,
    current_phase: Arc<RwLock<AutoTyperPhase>>,
    current_word: Arc<RwLock<Option<String>>>,
    reconnect_count: Arc<AtomicU32>,
}

impl Default for AutoTyperManager {
    fn default() -> Self {
        Self {
            config: Arc::new(RwLock::new(None)),
            status: Arc::new(RwLock::new(AutoTyperStatus {
                running: false,
                phase: AutoTyperPhase::Idle,
                words_typed: 0,
                words_total: 0,
                current_word: None,
                phase_ends_at: None,
                error: None,
            })),
            task_handle: Mutex::new(None),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            paused: Arc::new(AtomicBool::new(false)),
            words_typed: Arc::new(AtomicU32::new(0)),
            phase_started_at: Arc::new(AtomicU64::new(0)),
            phase_ends_at: Arc::new(AtomicU64::new(0)),
            current_phase: Arc::new(RwLock::new(AutoTyperPhase::Idle)),
            current_word: Arc::new(RwLock::new(None)),
            reconnect_count: Arc::new(AtomicU32::new(0)),
        }
    }
}

impl AutoTyperManager {
    /// Get current status
    pub async fn status(&self) -> AutoTyperStatus {
        let mut status = self.status.read().await.clone();
        status.words_typed = self.words_typed.load(Ordering::Relaxed);
        status.phase = *self.current_phase.read().await;
        status.current_word = self.current_word.read().await.clone();
        let ends_at = self.phase_ends_at.load(Ordering::Relaxed);
        status.phase_ends_at = if ends_at > 0 { Some(ends_at) } else { None };
        status
    }

    /// Check if running
    pub async fn is_running(&self) -> bool {
        self.status.read().await.running
    }

    /// Start the auto typer
    pub async fn start(&self, config: AutoTyperConfig, app_handle: tauri::AppHandle) -> Result<(), String> {
        if self.is_running().await {
            return Err("Auto Typer is already running".to_string());
        }

        if config.words.is_empty() {
            return Err("Word catalog cannot be empty".to_string());
        }

        if config.min_delay_ms > config.max_delay_ms {
            return Err("Minimum delay cannot exceed maximum delay".to_string());
        }

        if config.use_cdp {
            let cdp_status = crate::cdp_client::check_cdp_available(config.cdp_port).await;
            if !cdp_status.connected {
                return Err(cdp_status.error.unwrap_or_else(|| format!("Discord CDP is not connected on port {}", config.cdp_port)));
            }
        }

        let words_total = config.words.len() as u32;

        // Initialize state
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);
        self.words_typed.store(0, Ordering::SeqCst);
        self.reconnect_count.store(0, Ordering::SeqCst);

        *self.current_phase.write().await = AutoTyperPhase::Sending1;
        *self.current_word.write().await = None;

        let now = Instant::now();
        self.phase_started_at.store(now.elapsed().as_millis() as u64, Ordering::SeqCst);
        let phase_end = now.elapsed().as_millis() as u64 + (config.first_send_duration_sec as u64 * 1000);
        self.phase_ends_at.store(phase_end, Ordering::SeqCst);

        *self.config.write().await = Some(config.clone());

        let status = AutoTyperStatus {
            running: true,
            phase: AutoTyperPhase::Sending1,
            words_typed: 0,
            words_total,
            current_word: None,
            phase_ends_at: Some(phase_end),
            error: None,
        };
        *self.status.write().await = status.clone();

        let _ = app_handle.emit("auto-typer-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoTyper,
            &format!("Auto Typer started with {} words, CDP mode: {}", words_total, config.use_cdp),
            None,
        );

        // Spawn the scheduler task
        let manager = Arc::new(self.clone_inner());
        let task = tokio::spawn(async move {
            if let Err(e) = manager.run_scheduler(app_handle).await {
                log(
                    LogLevel::Error,
                    LogCategory::AutoTyper,
                    &format!("Auto Typer scheduler error: {}", e),
                    None,
                );
                manager.set_error(e.to_string()).await;
            }
        });

        *self.task_handle.lock().await = Some(task);

        Ok(())
    }

    /// Pause the auto typer
    pub async fn pause(&self, app_handle: tauri::AppHandle) -> Result<(), String> {
        if !self.is_running().await {
            return Err("Auto Typer is not running".to_string());
        }

        let phase = *self.current_phase.read().await;
        if phase == AutoTyperPhase::Waiting || phase == AutoTyperPhase::Stopped {
            return Err("Cannot pause in current phase".to_string());
        }

        self.paused.store(true, Ordering::SeqCst);
        *self.current_phase.write().await = AutoTyperPhase::Waiting; // Reuse waiting for pause

        let mut status = self.status.read().await.clone();
        status.phase = AutoTyperPhase::Waiting;
        *self.status.write().await = status.clone();

        let _ = app_handle.emit("auto-typer-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoTyper,
            "Auto Typer paused",
            None,
        );

        Ok(())
    }

    /// Resume the auto typer
    pub async fn resume(&self, app_handle: tauri::AppHandle) -> Result<(), String> {
        if !self.is_running().await {
            return Err("Auto Typer is not running".to_string());
        }

        self.paused.store(false, Ordering::SeqCst);

        // Resume from the correct phase
        let config = self.config.read().await.clone();
        let Some(config) = config else {
            return Err("No configuration found".to_string());
        };

        let words_typed = self.words_typed.load(Ordering::Relaxed);
        let now = Instant::now();

        // Determine which phase to resume
        let (phase, phase_duration_ms) = if words_typed == 0 {
            (AutoTyperPhase::Sending1, config.first_send_duration_sec * 1000)
        } else if words_typed < (config.words.len() as u32 / 2).max(1) {
            (AutoTyperPhase::Sending1, config.first_send_duration_sec * 1000)
        } else {
            (AutoTyperPhase::Sending2, config.total_send_duration_sec * 1000)
        };

        *self.current_phase.write().await = phase;
        self.phase_started_at.store(now.elapsed().as_millis() as u64, Ordering::SeqCst);
        let phase_end = now.elapsed().as_millis() as u64 + phase_duration_ms as u64;
        self.phase_ends_at.store(phase_end, Ordering::SeqCst);

        let mut status = self.status.read().await.clone();
        status.phase = phase;
        status.phase_ends_at = Some(phase_end);
        *self.status.write().await = status.clone();

        let _ = app_handle.emit("auto-typer-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoTyper,
            &format!("Auto Typer resumed in phase {:?}", phase),
            None,
        );

        Ok(())
    }

    /// Stop the auto typer
    pub async fn stop(&self, app_handle: tauri::AppHandle) -> Result<(), String> {
        if !self.is_running().await {
            return Ok(());
        }

        self.cancel_flag.store(true, Ordering::SeqCst);
        self.paused.store(false, Ordering::SeqCst);

        // Wait for task to finish
        if let Some(handle) = self.task_handle.lock().await.take() {
            let _ = handle.await;
        }

        *self.current_phase.write().await = AutoTyperPhase::Stopped;
        self.phase_ends_at.store(0, Ordering::SeqCst);

        let mut status = self.status.read().await.clone();
        status.running = false;
        status.phase = AutoTyperPhase::Stopped;
        status.phase_ends_at = None;
        *self.status.write().await = status.clone();

        let _ = app_handle.emit("auto-typer-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoTyper,
            &format!("Auto Typer stopped. Total words typed: {}", self.words_typed.load(Ordering::Relaxed)),
            None,
        );

        Ok(())
    }

    /// Internal clone for task
    fn clone_inner(&self) -> AutoTyperManagerInner {
        AutoTyperManagerInner {
            config: self.config.clone(),
            status: self.status.clone(),
            cancel_flag: self.cancel_flag.clone(),
            paused: self.paused.clone(),
            words_typed: self.words_typed.clone(),
            phase_started_at: self.phase_started_at.clone(),
            phase_ends_at: self.phase_ends_at.clone(),
            current_phase: self.current_phase.clone(),
            current_word: self.current_word.clone(),
            reconnect_count: self.reconnect_count.clone(),
        }
    }

    async fn set_error(&self, error: String) {
        *self.current_phase.write().await = AutoTyperPhase::Error;
        self.phase_ends_at.store(0, Ordering::SeqCst);

        let mut status = self.status.read().await.clone();
        status.phase = AutoTyperPhase::Error;
        status.error = Some(error.clone());
        status.phase_ends_at = None;
        *self.status.write().await = status.clone();
    }
}

impl AutoTyperManagerInner {
    async fn set_error(&self, error: String) {
        *self.current_phase.write().await = AutoTyperPhase::Error;
        self.phase_ends_at.store(0, Ordering::SeqCst);

        let mut status = self.status.read().await.clone();
        status.phase = AutoTyperPhase::Error;
        status.error = Some(error.clone());
        status.phase_ends_at = None;
        *self.status.write().await = status.clone();
    }
}

/// Inner state for the scheduler task (without Mutex for task_handle)
struct AutoTyperManagerInner {
    config: Arc<RwLock<Option<AutoTyperConfig>>>,
    status: Arc<RwLock<AutoTyperStatus>>,
    cancel_flag: Arc<AtomicBool>,
    paused: Arc<AtomicBool>,
    words_typed: Arc<AtomicU32>,
    phase_started_at: Arc<AtomicU64>,
    phase_ends_at: Arc<AtomicU64>,
    current_phase: Arc<RwLock<AutoTyperPhase>>,
    current_word: Arc<RwLock<Option<String>>>,
    reconnect_count: Arc<AtomicU32>,
}

impl AutoTyperManagerInner {
    async fn run_scheduler(&self, app_handle: tauri::AppHandle) -> Result<()> {
        let config = self.config.read().await.clone()
            .ok_or_else(|| anyhow::anyhow!("No configuration"))?;

        let words = config.words.clone();

        // Phase 1: First send duration
        if !self.run_sending_phase(&config, &words, AutoTyperPhase::Sending1, config.first_send_duration_sec, &app_handle).await? {
            return Ok(()); // Cancelled
        }

        // Check if cancelled during transition
        if self.cancel_flag.load(Ordering::SeqCst) {
            return Ok(());
        }

        // Phase 2: Wait duration
        *self.current_phase.write().await = AutoTyperPhase::Waiting;
        let now = Instant::now();
        self.phase_started_at.store(now.elapsed().as_millis() as u64, Ordering::SeqCst);
        let phase_end = now.elapsed().as_millis() as u64 + (config.wait_duration_sec as u64 * 1000);
        self.phase_ends_at.store(phase_end, Ordering::SeqCst);

        let mut status = self.status.read().await.clone();
        status.phase = AutoTyperPhase::Waiting;
        status.phase_ends_at = Some(phase_end);
        *self.status.write().await = status.clone();
        let _ = app_handle.emit("auto-typer-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoTyper,
            &format!("Auto Typer entering wait phase for {} seconds", config.wait_duration_sec),
            None,
        );

        let wait_start = Instant::now();
        while wait_start.elapsed().as_secs() < config.wait_duration_sec as u64 {
            if self.cancel_flag.load(Ordering::SeqCst) {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(500)).await;
        }

        // Check if cancelled during transition
        if self.cancel_flag.load(Ordering::SeqCst) {
            return Ok(());
        }

        // Phase 3: Total send duration (second sending phase)
        if !self.run_sending_phase(&config, &words, AutoTyperPhase::Sending2, config.total_send_duration_sec, &app_handle).await? {
            return Ok(()); // Cancelled
        }

        // Completed normally
        *self.current_phase.write().await = AutoTyperPhase::Stopped;
        self.phase_ends_at.store(0, Ordering::SeqCst);

        let mut status = self.status.read().await.clone();
        status.running = false;
        status.phase = AutoTyperPhase::Stopped;
        status.phase_ends_at = None;
        *self.status.write().await = status.clone();

        let _ = app_handle.emit("auto-typer-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoTyper,
            &format!("Auto Typer completed. Total words typed: {}", self.words_typed.load(Ordering::Relaxed)),
            None,
        );

        Ok(())
    }

    async fn run_sending_phase(
        &self,
        config: &AutoTyperConfig,
        words: &[String],
        phase: AutoTyperPhase,
        duration_sec: u32,
        app_handle: &tauri::AppHandle,
    ) -> Result<bool> {
        *self.current_phase.write().await = phase;
        let now = Instant::now();
        self.phase_started_at.store(now.elapsed().as_millis() as u64, Ordering::SeqCst);
        let phase_end = now.elapsed().as_millis() as u64 + (duration_sec as u64 * 1000);
        self.phase_ends_at.store(phase_end, Ordering::SeqCst);

        let mut status = self.status.read().await.clone();
        status.phase = phase;
        status.phase_ends_at = Some(phase_end);
        *self.status.write().await = status.clone();
        let _ = app_handle.emit("auto-typer-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoTyper,
            &format!("Auto Typer {:?} phase started for {} seconds", phase, duration_sec),
            None,
        );

        let phase_start = Instant::now();
        let mut last_send = Instant::now();
        let mut rng = SmallRng::from_rng(&mut rand::rng());

        while phase_start.elapsed().as_secs() < duration_sec as u64 {
            if self.cancel_flag.load(Ordering::SeqCst) {
                return Ok(false);
            }

            // Handle pause
            while self.paused.load(Ordering::SeqCst) {
                if self.cancel_flag.load(Ordering::SeqCst) {
                    return Ok(false);
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }

            let elapsed = last_send.elapsed();
            let min_delay = Duration::from_millis(config.min_delay_ms as u64);
            let max_delay = Duration::from_millis(config.max_delay_ms as u64);

            if elapsed < min_delay {
                tokio::time::sleep(min_delay - elapsed).await;
                continue;
            }

            // Pick random word
            let word = words[rng.random_range(0..words.len())].clone();
            *self.current_word.write().await = Some(word.clone());

            let mut status = self.status.read().await.clone();
            status.current_word = Some(word.clone());
            *self.status.write().await = status.clone();
            let _ = app_handle.emit("auto-typer-status-changed", &status);

            // Send the word via CDP
            if config.use_cdp {
                if let Err(e) = self.send_word_via_cdp(config.cdp_port, &word).await {
                    log(
                        LogLevel::Warn,
                        LogCategory::AutoTyper,
                        &format!("Failed to send word via CDP: {}", e),
                        None,
                    );
                    // Don't stop on send failure, just log and continue
                }
            }

            self.words_typed.fetch_add(1, Ordering::SeqCst);

            let mut status = self.status.read().await.clone();
            status.words_typed = self.words_typed.load(Ordering::Relaxed);
            *self.status.write().await = status.clone();
            let _ = app_handle.emit("auto-typer-status-changed", &status);

            last_send = Instant::now();

            // Random delay for next word
            let next_delay = rng.random_range(config.min_delay_ms..=config.max_delay_ms);
            tokio::time::sleep(Duration::from_millis(next_delay as u64)).await;
        }

        Ok(true)
    }

    async fn send_word_via_cdp(&self, port: u16, word: &str) -> Result<()> {
        // JavaScript to type a word into the active Discord chat input
        // This finds the chat textarea and simulates typing
        let js_code = format!(
            r#"
            (async () => {{
                try {{
                    // Find the chat input - Discord uses a textarea or contenteditable div
                    const selectors = [
                        'textarea[aria-label*="Message"]',
                        'textarea[placeholder*="Message"]',
                        '[role="textbox"][aria-label*="Message"]',
                        '.channelTextArea textarea',
                        '[data-slate-editor="true"]',
                        'div[contenteditable="true"][data-slate-editor="true"]'
                    ];

                    let input = null;
                    for (const sel of selectors) {{
                        const el = document.querySelector(sel);
                        if (el) {{ input = el; break; }}
                    }}

                    if (!input) {{
                        // Try to find any focused editable element
                        const active = document.activeElement;
                        if (active && (active.tagName === 'TEXTAREA' || active.isContentEditable)) {{
                            input = active;
                        }}
                    }}

                    if (!input) {{
                        return "No chat input found";
                    }}

                    // Focus the input
                    input.focus();

                    // For contenteditable divs (Slate editor)
                    if (input.isContentEditable) {{
                        // Get the current selection
                        const selection = window.getSelection();
                        if (selection && selection.rangeCount > 0) {{
                            const range = selection.getRangeAt(0);
                            // Delete selected content
                            range.deleteContents();
                            // Insert text
                            const textNode = document.createTextNode({word_json});
                            range.insertNode(textNode);
                            // Move cursor after inserted text
                            range.setStartAfter(textNode);
                            range.setEndAfter(textNode);
                            selection.removeAllRanges();
                            selection.addRange(range);
                        }} else {{
                            // No selection, just append
                            input.textContent += {word_json};
                        }}

                        // Dispatch input event
                        input.dispatchEvent(new InputEvent('input', {{ bubbles: true, cancelable: true }}));
                    }} else {{
                        // For textarea/input elements
                        const start = input.selectionStart;
                        const end = input.selectionEnd;
                        const value = input.value;
                        input.value = value.slice(0, start) + {word_json} + value.slice(end);
                        input.selectionStart = input.selectionEnd = start + {word_json}.length;

                        // Dispatch input event
                        input.dispatchEvent(new InputEvent('input', {{ bubbles: true, cancelable: true }}));
                    }}

                    // Press Enter to send
                    const enterEvent = new KeyboardEvent('keydown', {{
                        key: 'Enter',
                        code: 'Enter',
                        keyCode: 13,
                        which: 13,
                        bubbles: true,
                        cancelable: true
                    }});
                    input.dispatchEvent(enterEvent);

                    return "Sent: " + {word_json};
                }} catch (e) {{
                    return "Error: " + e.message;
                }}
            }})()
            "#,
            word_json = serde_json::to_string(word).unwrap()
        );

        let result = execute_js_via_primary_discord_target(port, &js_code, true, 10).await?;

        log(
            LogLevel::Debug,
            LogCategory::AutoTyper,
            &format!("CDP send result: {}", result),
            None,
        );

        Ok(())
    }
}

impl Clone for AutoTyperManager {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            status: self.status.clone(),
            task_handle: Mutex::new(None), // Task handle not cloned
            cancel_flag: self.cancel_flag.clone(),
            paused: self.paused.clone(),
            words_typed: self.words_typed.clone(),
            phase_started_at: self.phase_started_at.clone(),
            phase_ends_at: self.phase_ends_at.clone(),
            current_phase: self.current_phase.clone(),
            current_word: self.current_word.clone(),
            reconnect_count: self.reconnect_count.clone(),
        }
    }
}

// Add to models.rs LogCategory
// We'll need to add AutoTyper to LogCategory in logger.rs