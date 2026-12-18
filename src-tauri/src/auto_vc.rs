//! Auto VC - CDP-based Discord voice channel automation
//!
//! Joins a voice channel and maintains connection with auto-reconnect and AFK timeout handling.

use crate::cdp_client::{execute_js_via_primary_discord_target, get_primary_discord_target};
use crate::models::{AutoVcConfig, AutoVcPhase, AutoVcStatus};
use crate::logger::{log, LogCategory, LogLevel};
use anyhow::{Context, Result};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering};
use std::sync::Arc;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};
use tauri::Emitter;
use tokio::sync::{Mutex, RwLock};

/// Auto VC state manager
pub struct AutoVcManager {
    config: Arc<RwLock<Option<AutoVcConfig>>>,
    status: Arc<RwLock<AutoVcStatus>>,
    task_handle: Mutex<Option<tokio::task::JoinHandle<()>>>,
    cancel_flag: Arc<AtomicBool>,
    connected_at: Arc<AtomicU64>,
    last_reconnect_at: Arc<AtomicU64>,
    reconnect_count: Arc<AtomicU32>,
    current_phase: Arc<RwLock<AutoVcPhase>>,
}

impl Default for AutoVcManager {
    fn default() -> Self {
        Self {
            config: Arc::new(RwLock::new(None)),
            status: Arc::new(RwLock::new(AutoVcStatus {
                running: false,
                phase: AutoVcPhase::Idle,
                connected_at: None,
                last_reconnect_at: None,
                reconnect_count: 0,
                error: None,
            })),
            task_handle: Mutex::new(None),
            cancel_flag: Arc::new(AtomicBool::new(false)),
            connected_at: Arc::new(AtomicU64::new(0)),
            last_reconnect_at: Arc::new(AtomicU64::new(0)),
            reconnect_count: Arc::new(AtomicU32::new(0)),
            current_phase: Arc::new(RwLock::new(AutoVcPhase::Idle)),
        }
    }
}

impl AutoVcManager {
    /// Get current status
    pub async fn status(&self) -> AutoVcStatus {
        let mut status = self.status.read().await.clone();
        status.phase = *self.current_phase.read().await;
        status.reconnect_count = self.reconnect_count.load(Ordering::Relaxed);
        let connected = self.connected_at.load(Ordering::Relaxed);
        status.connected_at = if connected > 0 { Some(connected) } else { None };
        let reconnect = self.last_reconnect_at.load(Ordering::Relaxed);
        status.last_reconnect_at = if reconnect > 0 { Some(reconnect) } else { None };
        status
    }

    /// Check if running
    pub async fn is_running(&self) -> bool {
        self.status.read().await.running
    }

    /// Start the auto VC
    pub async fn start(&self, config: AutoVcConfig, app_handle: tauri::AppHandle) -> Result<(), String> {
        if self.is_running().await {
            return Err("Auto VC is already running".to_string());
        }

        if config.guild_id.trim().is_empty() {
            return Err("Guild ID is required".to_string());
        }

        if config.channel_id.trim().is_empty() {
            return Err("Channel ID is required".to_string());
        }

        let cdp_status = crate::cdp_client::check_cdp_available(config.cdp_port).await;
        if !cdp_status.connected {
            return Err(cdp_status.error.unwrap_or_else(|| format!("Discord CDP is not connected on port {}", config.cdp_port)));
        }

        // Initialize state
        self.cancel_flag.store(false, Ordering::SeqCst);
        self.reconnect_count.store(0, Ordering::SeqCst);
        self.connected_at.store(0, Ordering::SeqCst);
        self.last_reconnect_at.store(0, Ordering::SeqCst);

        *self.current_phase.write().await = AutoVcPhase::Connecting;

        *self.config.write().await = Some(config.clone());

        let status = AutoVcStatus {
            running: true,
            phase: AutoVcPhase::Connecting,
            connected_at: None,
            last_reconnect_at: None,
            reconnect_count: 0,
            error: None,
        };
        *self.status.write().await = status.clone();

        let _ = app_handle.emit("auto-vc-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoVc,
            &format!("Auto VC starting: guild={}, channel={}", config.guild_id, config.channel_id),
            None,
        );

        // Spawn the connection task
        let manager = Arc::new(self.clone_inner());
        let task = tokio::spawn(async move {
            if let Err(e) = manager.run_connection(app_handle).await {
                log(
                    LogLevel::Error,
                    LogCategory::AutoVc,
                    &format!("Auto VC connection error: {}", e),
                    None,
                );
                manager.set_error(e.to_string()).await;
            }
        });

        *self.task_handle.lock().await = Some(task);

        Ok(())
    }

    /// Stop the auto VC
    pub async fn stop(&self, app_handle: tauri::AppHandle) -> Result<(), String> {
        if !self.is_running().await {
            return Ok(());
        }

        self.cancel_flag.store(true, Ordering::SeqCst);

        // Try to leave the voice channel gracefully
        if let Some(config) = self.config.read().await.as_ref() {
            let _ = self.leave_voice_channel(config.cdp_port).await;
        }

        // Wait for task to finish
        if let Some(handle) = self.task_handle.lock().await.take() {
            let _ = handle.await;
        }

        *self.current_phase.write().await = AutoVcPhase::Disconnected;

        let mut status = self.status.read().await.clone();
        status.running = false;
        status.phase = AutoVcPhase::Disconnected;
        *self.status.write().await = status.clone();

        let _ = app_handle.emit("auto-vc-status-changed", &status);

        log(
            LogLevel::Info,
            LogCategory::AutoVc,
            &format!("Auto VC stopped. Reconnects: {}", self.reconnect_count.load(Ordering::Relaxed)),
            None,
        );

        Ok(())
    }

    /// Internal clone for task
    fn clone_inner(&self) -> AutoVcManagerInner {
        AutoVcManagerInner {
            config: self.config.clone(),
            status: self.status.clone(),
            cancel_flag: self.cancel_flag.clone(),
            connected_at: self.connected_at.clone(),
            last_reconnect_at: self.last_reconnect_at.clone(),
            reconnect_count: self.reconnect_count.clone(),
            current_phase: self.current_phase.clone(),
        }
    }

    async fn set_error(&self, error: String) {
        *self.current_phase.write().await = AutoVcPhase::Error;

        let mut status = self.status.read().await.clone();
        status.phase = AutoVcPhase::Error;
        status.error = Some(error.clone());
        *self.status.write().await = status.clone();
    }

    /// Leave voice channel (public wrapper for stop)
    async fn leave_voice_channel(&self, port: u16) -> Result<()> {
        self.leave_voice_channel_inner(port).await
    }

    async fn leave_voice_channel_inner(&self, port: u16) -> Result<()> {
        let js_code = r#"
            (async () => {
                try {
                    // Try to disconnect via Discord's internal API
                    const webpackChunk = window.webpackChunkdiscord_app;
                    if (!webpackChunk) {
                        return "Discord webpack not found";
                    }

                    const req = webpackChunk.push([[Symbol()], {}, r => r]);
                    webpackChunk.pop();

                    for (const [, module] of Object.entries(req.c)) {
                        try {
                            const exports = module.exports;
                            if (exports?.default?.disconnectFromVoice) {
                                await exports.default.disconnectFromVoice();
                                return "Disconnected via voice module";
                            }
                            if (exports?.disconnectFromVoice) {
                                await exports.disconnectFromVoice();
                                return "Disconnected via voice module";
                            }
                            if (exports?.default?.transitionToVoiceChannel) {
                                await exports.default.transitionToVoiceChannel(null);
                                return "Disconnected via transition";
                            }
                        } catch (e) {}
                    }

                    // Fallback: click disconnect button
                    const disconnectBtn = document.querySelector('button[aria-label*="Disconnect"], button[aria-label*="Leave Voice"]');
                    if (disconnectBtn) {
                        disconnectBtn.click();
                        return "Clicked disconnect button";
                    }

                    return "Could not find disconnect method";
                } catch (e) {
                    return "Error: " + e.message;
                }
            })()
        "#;

        let result = execute_js_via_primary_discord_target(port, js_code, true, 10).await?;

        log(
            LogLevel::Debug,
            LogCategory::AutoVc,
            &format!("Leave VC result: {}", result),
            None,
        );

        Ok(())
    }
}

/// Inner state for the connection task
struct AutoVcManagerInner {
    config: Arc<RwLock<Option<AutoVcConfig>>>,
    status: Arc<RwLock<AutoVcStatus>>,
    cancel_flag: Arc<AtomicBool>,
    connected_at: Arc<AtomicU64>,
    last_reconnect_at: Arc<AtomicU64>,
    reconnect_count: Arc<AtomicU32>,
    current_phase: Arc<RwLock<AutoVcPhase>>,
}

impl AutoVcManagerInner {
    async fn run_connection(&self, app_handle: tauri::AppHandle) -> Result<()> {
        loop {
            if self.cancel_flag.load(Ordering::SeqCst) {
                return Ok(());
            }

            let config = self.config.read().await.clone()
                .ok_or_else(|| anyhow::anyhow!("No configuration"))?;

            // Attempt to join voice channel
            *self.current_phase.write().await = AutoVcPhase::Connecting;

            let mut status = self.status.read().await.clone();
            status.phase = AutoVcPhase::Connecting;
            *self.status.write().await = status.clone();
            let _ = app_handle.emit("auto-vc-status-changed", &status);

            log(
                LogLevel::Info,
                LogCategory::AutoVc,
                &format!("Connecting to voice channel: {}/{}", config.guild_id, config.channel_id),
                None,
            );

            match self.join_voice_channel(config.cdp_port, &config.guild_id, &config.channel_id, config.self_mute, config.self_deaf).await {
                Ok(_) => {
                    // Connected successfully
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
                    self.connected_at.store(now, Ordering::SeqCst);
                    self.last_reconnect_at.store(now, Ordering::SeqCst);

                    *self.current_phase.write().await = AutoVcPhase::Connected;

                    let mut status = self.status.read().await.clone();
                    status.phase = AutoVcPhase::Connected;
                    status.connected_at = Some(now);
                    status.last_reconnect_at = Some(now);
                    status.reconnect_count = self.reconnect_count.load(Ordering::Relaxed);
                    *self.status.write().await = status.clone();
                    let _ = app_handle.emit("auto-vc-status-changed", &status);

                    log(
                        LogLevel::Info,
                        LogCategory::AutoVc,
                        "Voice channel connected successfully",
                        None,
                    );

                    // Monitor connection
                    if let Err(e) = self.monitor_connection(&config, &app_handle).await {
                        log(
                            LogLevel::Warn,
                            LogCategory::AutoVc,
                            &format!("Connection monitor error: {}", e),
                            None,
                        );
                    }
                }
                Err(e) => {
                    log(
                        LogLevel::Warn,
                        LogCategory::AutoVc,
                        &format!("Failed to join voice channel: {}", e),
                        None,
                    );

                    if !config.auto_reconnect || self.cancel_flag.load(Ordering::SeqCst) {
                        return Err(e);
                    }

                    // Wait before retry
                    *self.current_phase.write().await = AutoVcPhase::Reconnecting;

                    let mut status = self.status.read().await.clone();
                    status.phase = AutoVcPhase::Reconnecting;
                    *self.status.write().await = status.clone();
                    let _ = app_handle.emit("auto-vc-status-changed", &status);

                    tokio::time::sleep(Duration::from_secs(config.reconnect_delay_sec as u64)).await;

                    if self.cancel_flag.load(Ordering::SeqCst) {
                        return Ok(());
                    }

                    self.reconnect_count.fetch_add(1, Ordering::SeqCst);
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
                    self.last_reconnect_at.store(now, Ordering::SeqCst);
                    continue;
                }
            }

            // Check if we should reconnect
            if !config.auto_reconnect || self.cancel_flag.load(Ordering::SeqCst) {
                break;
            }

            // Wait before reconnecting
            tokio::time::sleep(Duration::from_secs(config.reconnect_delay_sec as u64)).await;

            if self.cancel_flag.load(Ordering::SeqCst) {
                break;
            }

            self.reconnect_count.fetch_add(1, Ordering::SeqCst);
            let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
            self.last_reconnect_at.store(now, Ordering::SeqCst);
        }

        Ok(())
    }

    async fn monitor_connection(&self, config: &AutoVcConfig, app_handle: &tauri::AppHandle) -> Result<()> {
        let mut last_check = Instant::now();
        let check_interval = Duration::from_secs(10);

        while !self.cancel_flag.load(Ordering::SeqCst) {
            if last_check.elapsed() >= check_interval {
                // Check if still connected
                if !self.is_voice_connected(config.cdp_port).await? {
                    log(
                        LogLevel::Warn,
                        LogCategory::AutoVc,
                        "Voice connection lost, will attempt reconnect",
                        None,
                    );
                    break;
                }
                last_check = Instant::now();
            }

            // Check AFK timeout
            if config.afk_timeout_sec > 0 {
                let connected_at = self.connected_at.load(Ordering::Relaxed);
                if connected_at > 0 {
                    let now = SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_secs();
                    if now - connected_at >= config.afk_timeout_sec as u64 {
                        log(
                            LogLevel::Info,
                            LogCategory::AutoVc,
                            &format!("AFK timeout reached ({}s), leaving channel", config.afk_timeout_sec),
                            None,
                        );
                        break;
                    }
                }
            }

            tokio::time::sleep(Duration::from_secs(1)).await;
        }

        Ok(())
    }

    async fn join_voice_channel(&self, port: u16, guild_id: &str, channel_id: &str, self_mute: bool, self_deaf: bool) -> Result<()> {
        let js_code = format!(
            r#"
            (async () => {{
                try {{
                    // Find the Discord voice state WebSocket or use the internal API
                    // Discord uses a WebSocket for voice connections

                    // First, try to navigate to the voice channel
                    const channelUrl = `https://discord.com/channels/{guild_id}/{channel_id}`;
                    if (window.location.href !== channelUrl) {{
                        window.location.href = channelUrl;
                        // Wait for navigation
                        await new Promise(r => setTimeout(r, 2000));
                    }}

                    // Try to find and click the voice channel connect button
                    const connectSelectors = [
                        'button[aria-label*="Join Voice"]',
                        'button[aria-label*="Connect to Voice"]',
                        '[data-list-item-id*="voice"] button',
                        '.channelName-3KPsGw', // voice channel name click
                    ];

                    // Try to use Discord's internal voice connection API
                    // Look for the voice state store
                    const webpackChunk = window.webpackChunkdiscord_app;
                    if (!webpackChunk) {{
                        return "Discord webpack not found";
                    }}

                    const req = webpackChunk.push([[Symbol()], {{}}, r => r]);
                    webpackChunk.pop();

                    let voiceStore = null;
                    let voiceModule = null;

                    for (const [, module] of Object.entries(req.c)) {{
                        try {{
                            const exports = module.exports;
                            if (exports?.default?.getVoiceStateForChannel)) {{
                                voiceStore = exports.default;
                                break;
                            }}
                            // Try various store names
                            if (exports?.getVoiceStateForChannel) {{
                                voiceStore = exports;
                                break;
                            }}
                            if (exports?.default?.connectToVoiceChannel) {{
                                voiceModule = exports.default;
                                break;
                            }}
                            if (exports?.connectToVoiceChannel) {{
                                voiceModule = exports;
                                break;
                            }}
                        }} catch (e) {{}}
                    }}

                    if (voiceModule) {{
                        // Try to connect via the module
                        try {{
                            await voiceModule.connectToVoiceChannel({guild_id_json}, {channel_id_json}, {{
                                selfMute: {self_mute_json},
                                selfDeaf: {self_deaf_json},
                                selfVideo: false
                            }});
                            return "Connected via voice module";
                        }} catch (e) {{
                            return "Module connect failed: " + e.message;
                        }}
                    }}

                    // Fallback: simulate clicking the voice channel in the UI
                    const voiceChannelElements = document.querySelectorAll('[data-list-item-id*="voice"], [aria-label*="Voice Channel"]');
                    for (const el of voiceChannelElements) {{
                        if (el.textContent?.includes({channel_name_json}) || el.getAttribute('data-list-item-id')?.includes({channel_id_json})) {{
                            el.click();
                            await new Promise(r => setTimeout(r, 500));
                            // Look for join button
                            const joinBtn = document.querySelector('button[aria-label*="Join"], button[aria-label*="Connect"]');
                            if (joinBtn) {{
                                joinBtn.click();
                                return "Clicked join button";
                            }}
                        }}
                    }}

                    // Try the newer Discord UI approach - click the channel then the connect button
                    const channelLinks = document.querySelectorAll('a[href*="/channels/{guild_id}/{channel_id}"]');
                    for (const link of channelLinks) {{
                        link.click();
                        await new Promise(r => setTimeout(r, 1000));
                        const connectBtn = document.querySelector('button[aria-label*="Connect"], button[aria-label*="Join"]');
                        if (connectBtn) {{
                            connectBtn.click();
                            return "Connected via channel link";
                        }}
                    }}

                    return "Could not find voice channel or connect button";
                }} catch (e) {{
                    return "Error: " + e.message;
                }}
            }})()
            "#,
            guild_id_json = serde_json::to_string(guild_id).unwrap(),
            channel_id_json = serde_json::to_string(channel_id).unwrap(),
            self_mute_json = self_mute,
            self_deaf_json = self_deaf,
            channel_name_json = serde_json::to_string(&format!("#{}", channel_id)).unwrap(), // This won't work well, but it's a fallback
        );

        let result = execute_js_via_primary_discord_target(port, &js_code, true, 15).await?;

        log(
            LogLevel::Debug,
            LogCategory::AutoVc,
            &format!("Join VC result: {}", result),
            None,
        );

        if result.contains("Error") || result.contains("failed") || result.contains("Could not") {
            anyhow::bail!("Failed to join voice channel: {}", result);
        }

        Ok(())
    }

    async fn leave_voice_channel(&self, port: u16) -> Result<()> {
        let js_code = r#"
            (async () => {
                try {
                    // Try to disconnect via Discord's internal API
                    const webpackChunk = window.webpackChunkdiscord_app;
                    if (!webpackChunk) {
                        return "Discord webpack not found";
                    }

                    const req = webpackChunk.push([[Symbol()], {}, r => r]);
                    webpackChunk.pop();

                    for (const [, module] of Object.entries(req.c)) {
                        try {
                            const exports = module.exports;
                            if (exports?.default?.disconnectFromVoice) {
                                await exports.default.disconnectFromVoice();
                                return "Disconnected via voice module";
                            }
                            if (exports?.disconnectFromVoice) {
                                await exports.disconnectFromVoice();
                                return "Disconnected via voice module";
                            }
                            if (exports?.default?.transitionToVoiceChannel) {
                                await exports.default.transitionToVoiceChannel(null);
                                return "Disconnected via transition";
                            }
                        } catch (e) {}
                    }

                    // Fallback: click disconnect button
                    const disconnectBtn = document.querySelector('button[aria-label*="Disconnect"], button[aria-label*="Leave Voice"]');
                    if (disconnectBtn) {
                        disconnectBtn.click();
                        return "Clicked disconnect button";
                    }

                    return "Could not find disconnect method";
                } catch (e) {
                    return "Error: " + e.message;
                }
            })()
        "#;

        let result = execute_js_via_primary_discord_target(port, js_code, true, 10).await?;

        log(
            LogLevel::Debug,
            LogCategory::AutoVc,
            &format!("Leave VC result: {}", result),
            None,
        );

        Ok(())
    }

    async fn is_voice_connected(&self, port: u16) -> Result<bool> {
        let js_code = r#"
            (async () => {
                try {
                    const webpackChunk = window.webpackChunkdiscord_app;
                    if (!webpackChunk) {
                        return "false";
                    }

                    const req = webpackChunk.push([[Symbol()], {}, r => r]);
                    webpackChunk.pop();

                    for (const [, module] of Object.entries(req.c)) {
                        try {
                            const exports = module.exports;
                            // Check for voice connection state
                            if (exports?.default?.getVoiceStateForChannel) {
                                // If we can get voice state, we're likely connected
                                const state = exports.default.getVoiceStateForChannel();
                                return state ? "true" : "false";
                            }
                            if (exports?.getVoiceStateForChannel) {
                                const state = exports.getVoiceStateForChannel();
                                return state ? "true" : "false";
                            }
                            // Check for connected voice channel
                            if (exports?.default?.connectedChannelId) {
                                return exports.default.connectedChannelId ? "true" : "false";
                            }
                        } catch (e) {}
                    }

                    // Fallback: check for voice UI elements
                    const disconnectBtn = document.querySelector('button[aria-label*="Disconnect"], button[aria-label*="Leave Voice"]');
                    return disconnectBtn ? "true" : "false";
                } catch (e) {
                    return "false";
                }
            })()
        "#;

        let result = execute_js_via_primary_discord_target(port, js_code, true, 5).await?;

        Ok(result.trim() == "true")
    }

    async fn set_error(&self, error: String) {
        *self.current_phase.write().await = AutoVcPhase::Error;

        let mut status = self.status.read().await.clone();
        status.phase = AutoVcPhase::Error;
        status.error = Some(error.clone());
        *self.status.write().await = status.clone();
    }
}

impl Clone for AutoVcManager {
    fn clone(&self) -> Self {
        Self {
            config: self.config.clone(),
            status: self.status.clone(),
            task_handle: Mutex::new(None),
            cancel_flag: self.cancel_flag.clone(),
            connected_at: self.connected_at.clone(),
            last_reconnect_at: self.last_reconnect_at.clone(),
            reconnect_count: self.reconnect_count.clone(),
            current_phase: self.current_phase.clone(),
        }
    }
}