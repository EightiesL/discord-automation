<script setup lang="ts">
import { ref, computed, onMounted, watch } from 'vue'
import { Card, CardHeader, CardTitle, CardContent, CardDescription } from '@/components/ui/card'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Loader2, Play, Pause, Square, CheckCircle, AlertCircle, Info } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'
import { useQuestsStore } from '@/stores/quests'
import { useToastStore } from '@/stores/toast'
import {
  startAutoTyper,
  pauseAutoTyper,
  resumeAutoTyper,
  stopAutoTyper,
  getAutoTyperStatus,
  type AutoTyperConfig,
  type AutoTyperStatus,
} from '@/api/tauri'

const { t } = useI18n()
const store = useQuestsStore()
const toastStore = useToastStore()

const isRunning = ref(false)
const isPaused = ref(false)
const status = ref<AutoTyperStatus | null>(null)
const loading = ref(false)
const error = ref<string | null>(null)
const success = ref<string | null>(null)

const words = ref('')
const minDelayMs = ref(2000)
const maxDelayMs = ref(5000)

const sendHours1 = ref(0)
const sendMinutes1 = ref(10)
const waitHours = ref(0)
const waitMinutes = ref(5)
const totalHours = ref(0)
const totalMinutes = ref(20)
const afkHours = ref(0)
const afkMinutes = ref(0)

const useCdp = ref(false)

const firstSendDurationSec = computed(() => sendHours1.value * 3600 + sendMinutes1.value * 60)
const waitDurationSec = computed(() => waitHours.value * 3600 + waitMinutes.value * 60)
const totalSendDurationSec = computed(() => totalHours.value * 3600 + totalMinutes.value * 60)
const afkStopEnabled = computed(() => afkHours.value > 0 || afkMinutes.value > 0)

function parseWords(input: string): string[] {
  return input.split(/\r?\n/).map(w => w.trim()).filter(w => w.length > 0)
}

const wordList = computed(() => parseWords(words.value))
const wordCount = computed(() => wordList.value.length)

async function refreshStatus() {
  try {
    const s = await getAutoTyperStatus()
    status.value = s
    isRunning.value = s.running
    isPaused.value = s.phase === 'waiting' || s.phase === 'sending1' || s.phase === 'sending2'
  } catch (e) {
    console.warn('Failed to get auto typer status:', e)
  }
}

async function handleStart() {
  if (wordCount.value === 0) {
    error.value = 'Add at least one word to the catalog'
    return
  }
  if (minDelayMs.value < 0 || maxDelayMs.value < minDelayMs.value) {
    error.value = 'Invalid delays: max must be >= min >= 0'
    return
  }
  if (sendMinutes1.value >= 60 || waitMinutes.value >= 60 || totalMinutes.value >= 60 || afkMinutes.value >= 60) {
    error.value = 'Minutes must be 0-59'
    return
  }

  error.value = null
  success.value = null
  loading.value = true

  const config: AutoTyperConfig = {
    words: wordList.value,
    minDelayMs: minDelayMs.value,
    maxDelayMs: maxDelayMs.value,
    firstSendDurationSec: firstSendDurationSec.value,
    waitDurationSec: waitDurationSec.value,
    totalSendDurationSec: totalSendDurationSec.value,
    afkStopEnabled: afkStopEnabled.value,
    useCdp: useCdp.value && store.cdpAvailable,
    cdpPort: store.cdpPort,
  }

  try {
    await startAutoTyper(config)
    success.value = 'Auto Typer started'
    await refreshStatus()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
    toastStore.error({ title: t('auto_typer.start_failed'), description: error.value })
  } finally {
    loading.value = false
  }
}

async function handlePause() {
  loading.value = true
  try {
    if (isPaused.value) {
      await resumeAutoTyper()
      success.value = 'Resumed'
    } else {
      await pauseAutoTyper()
      success.value = 'Paused'
    }
    await refreshStatus()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
}

async function handleStop() {
  loading.value = true
  try {
    await stopAutoTyper()
    success.value = 'Stopped'
    await refreshStatus()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
  } finally {
    loading.value = false
  }
}

onMounted(async () => {
  await refreshStatus()
  // Load saved words from localStorage
  const saved = localStorage.getItem('autoTyper_words')
  if (saved) words.value = saved
})

watch(words, (val) => {
  localStorage.setItem('autoTyper_words', val)
})
</script>

<template>
  <div class="space-y-6">
    <div>
      <h1 class="text-2xl font-semibold">{{ t('auto_typer.title') }}</h1>
      <p class="text-muted-foreground mt-1">{{ t('auto_typer.description') }}</p>
    </div>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_typer.word_catalog') }}</CardTitle>
        <CardDescription>{{ t('auto_typer.word_catalog_desc') }}</CardDescription>
      </CardHeader>
      <CardContent>
        <textarea
          v-model="words"
          class="w-full h-32 font-mono text-sm p-3 border rounded-md bg-background resize-none"
          :placeholder="t('auto_typer.word_placeholder')"
          @input="error = null"
        />
        <div class="flex items-center justify-between mt-2 text-sm text-muted-foreground">
          <span>{{ wordCount }} {{ t('auto_typer.words_count') }}</span>
          <span v-if="useCdp && !store.cdpAvailable" class="text-destructive flex items-center gap-1">
            <AlertCircle class="h-3 w-3" />
            {{ t('auto_typer.cdp_not_available') }}
          </span>
        </div>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_typer.timing') }}</CardTitle>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="grid grid-cols-2 gap-4">
          <div>
            <Label>{{ t('auto_typer.min_delay') }} (ms)</Label>
            <Input v-model.number="minDelayMs" type="number" step="100" min="0" class="mt-1" />
          </div>
          <div>
            <Label>{{ t('auto_typer.max_delay') }} (ms)</Label>
            <Input v-model.number="maxDelayMs" type="number" step="100" min="0" class="mt-1" />
          </div>
        </div>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_typer.scheduler') }}</CardTitle>
        <CardDescription>{{ t('auto_typer.scheduler_desc') }}</CardDescription>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="grid grid-cols-4 gap-4">
          <div>
            <Label>{{ t('auto_typer.first_send') }}</Label>
            <div class="flex gap-2 mt-1">
              <Input v-model.number="sendHours1" type="number" min="0" max="23" style="width: 60px" placeholder="h" />
              <Input v-model.number="sendMinutes1" type="number" min="0" max="59" style="width: 60px" placeholder="m" />
            </div>
          </div>
          <div>
            <Label>{{ t('auto_typer.wait') }}</Label>
            <div class="flex gap-2 mt-1">
              <Input v-model.number="waitHours" type="number" min="0" max="23" style="width: 60px" placeholder="h" />
              <Input v-model.number="waitMinutes" type="number" min="0" max="59" style="width: 60px" placeholder="m" />
            </div>
          </div>
          <div>
            <Label>{{ t('auto_typer.total_send') }}</Label>
            <div class="flex gap-2 mt-1">
              <Input v-model.number="totalHours" type="number" min="0" max="23" style="width: 60px" placeholder="h" />
              <Input v-model.number="totalMinutes" type="number" min="0" max="59" style="width: 60px" placeholder="m" />
            </div>
          </div>
          <div>
            <Label>{{ t('auto_typer.afk_stop') }}</Label>
            <div class="flex gap-2 mt-1">
              <Input v-model.number="afkHours" type="number" min="0" max="23" style="width: 60px" placeholder="h" />
              <Input v-model.number="afkMinutes" type="number" min="0" max="59" style="width: 60px" placeholder="m" />
            </div>
          </div>
        </div>
        <div class="text-sm text-muted-foreground space-y-1">
          <div class="flex items-center gap-2">
            <Info class="h-3 w-3" />
            <span>{{ t('auto_typer.schedule_hint') }}</span>
          </div>
        </div>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_typer.send_mode') }}</CardTitle>
      </CardHeader>
      <CardContent>
        <div class="flex items-center gap-4">
          <label class="flex items-center gap-2 cursor-pointer">
            <input type="checkbox" v-model="useCdp" :disabled="!store.cdpAvailable" />
            <span>{{ t('auto_typer.use_cdp') }}</span>
          </label>
          <span v-if="useCdp && store.cdpAvailable" class="text-green-500 text-sm flex items-center gap-1">
            <CheckCircle class="h-3 w-3" />
            {{ t('auto_typer.cdp_ready', { port: store.cdpPort }) }}
          </span>
          <span v-if="useCdp && !store.cdpAvailable" class="text-destructive text-sm flex items-center gap-1">
            <AlertCircle class="h-3 w-3" />
            {{ t('auto_typer.cdp_not_connected') }}
          </span>
        </div>
        <p class="text-sm text-muted-foreground mt-2">{{ t('auto_typer.cdp_hint') }}</p>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_typer.status') }}</CardTitle>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="flex items-center gap-4">
          <div class="flex items-center gap-2">
            <span
              :class="[
                'h-3 w-3 rounded-full',
                isRunning ? (isPaused ? 'bg-yellow-500' : 'bg-green-500') : 'bg-muted',
              ]"
            />
            <span class="font-medium">
              {{ isRunning ? (isPaused ? t('auto_typer.paused') : t('auto_typer.running')) : t('auto_typer.idle') }}
            </span>
          </div>
          <div v-if="status" class="text-sm text-muted-foreground flex items-center gap-4">
            <span>{{ t('auto_typer.words_typed', { count: status.wordsTyped }) }}</span>
            <span v-if="status.phase">{{ t('auto_typer.phase', { phase: status.phase }) }}</span>
            <span v-if="status.currentWord">{{ t('auto_typer.current_word', { word: status.currentWord }) }}</span>
          </div>
        </div>

        <div class="flex gap-2 pt-2">
          <Button
            :disabled="loading || isRunning"
            @click="handleStart"
            :class="{ 'opacity-50': loading }"
          >
            <Loader2 v-if="loading" class="h-4 w-4 animate-spin mr-2" />
            <Play v-else class="h-4 w-4 mr-2" />
            {{ t('auto_typer.start') }}
          </Button>
          <Button
            variant="outline"
            :disabled="loading || !isRunning"
            @click="handlePause"
          >
            <Pause v-if="!isPaused" class="h-4 w-4 mr-2" />
            <Play v-else class="h-4 w-4 mr-2" />
            {{ isPaused ? t('auto_typer.resume') : t('auto_typer.pause') }}
          </Button>
          <Button
            variant="destructive"
            :disabled="loading || !isRunning"
            @click="handleStop"
          >
            <Square class="h-4 w-4 mr-2" />
            {{ t('auto_typer.stop') }}
          </Button>
        </div>

        <div v-if="error" class="text-destructive text-sm flex items-center gap-2">
          <AlertCircle class="h-4 w-4" />
          {{ error }}
        </div>
        <div v-if="success" class="text-green-500 text-sm flex items-center gap-2">
          <CheckCircle class="h-4 w-4" />
          {{ success }}
        </div>
      </CardContent>
    </Card>

    <Card class="border-amber-500/50 bg-amber-500/5 dark:bg-amber-900/10">
      <CardContent class="flex items-start gap-3">
        <Info class="h-5 w-5 text-amber-500 shrink-0 mt-0.5" />
        <div class="text-sm text-amber-700 dark:text-amber-300">
          <p class="font-medium">{{ t('auto_typer.warning_title') }}</p>
          <p class="mt-1">{{ t('auto_typer.warning_desc') }}</p>
        </div>
      </CardContent>
    </Card>
  </div>
</template>