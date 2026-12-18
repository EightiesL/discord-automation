<script setup lang="ts">
import { ref, onMounted } from 'vue'
import { Card, CardHeader, CardTitle, CardContent, CardDescription } from '@/components/ui/card'
import { Button } from '@/components/ui/button'
import { Input } from '@/components/ui/input'
import { Label } from '@/components/ui/label'
import { Switch } from '@/components/ui/switch'
import { Loader2, Mic, MicOff, CheckCircle, AlertCircle, Info } from 'lucide-vue-next'
import { useI18n } from 'vue-i18n'
import { useQuestsStore } from '@/stores/quests'
import { useToastStore } from '@/stores/toast'
import {
  startAutoVc,
  stopAutoVc,
  getAutoVcStatus,
  type AutoVcConfig,
  type AutoVcStatus,
} from '@/api/tauri'

const { t } = useI18n()
const store = useQuestsStore()
const toastStore = useToastStore()

const isRunning = ref(false)
const status = ref<AutoVcStatus | null>(null)
const loading = ref(false)
const error = ref<string | null>(null)
const success = ref<string | null>(null)

const channelId = ref('')
const guildId = ref('')
const selfMute = ref(true)
const selfDeaf = ref(false)
const autoReconnect = ref(true)
const reconnectDelay = ref(5)
const afkTimeout = ref(0)

async function refreshStatus() {
  try {
    const s = await getAutoVcStatus()
    status.value = s
    isRunning.value = s.running
  } catch (e) {
    console.warn('Failed to get auto VC status:', e)
  }
}

async function handleStart() {
  if (!channelId.value.trim()) {
    error.value = 'Channel ID is required'
    return
  }
  if (!store.cdpAvailable) {
    error.value = 'CDP is not available. Start Discord with CDP enabled.'
    return
  }

  error.value = null
  success.value = null
  loading.value = true

  const config: AutoVcConfig = {
    channelId: channelId.value.trim(),
    guildId: guildId.value.trim() || '',
    selfMute: selfMute.value,
    selfDeaf: selfDeaf.value,
    autoReconnect: autoReconnect.value,
    reconnectDelaySec: reconnectDelay.value,
    afkTimeoutSec: afkTimeout.value * 60,
    cdpPort: store.cdpPort,
  }

  try {
    await startAutoVc(config)
    success.value = 'Auto VC started'
    await refreshStatus()
  } catch (e) {
    error.value = e instanceof Error ? e.message : String(e)
    toastStore.error({ title: t('auto_vc.start_failed'), description: error.value })
  } finally {
    loading.value = false
  }
}

async function handleStop() {
  loading.value = true
  try {
    await stopAutoVc()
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
})
</script>

<template>
  <div class="space-y-6">
    <div>
      <h1 class="text-2xl font-semibold">{{ t('auto_vc.title') }}</h1>
      <p class="text-muted-foreground mt-1">{{ t('auto_vc.description') }}</p>
    </div>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_vc.connection') }}</CardTitle>
        <CardDescription>{{ t('auto_vc.connection_desc') }}</CardDescription>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="grid grid-cols-2 gap-4">
          <div>
            <Label>{{ t('auto_vc.channel_id') }}</Label>
            <Input
              v-model="channelId"
              type="text"
              :placeholder="t('auto_vc.channel_id_placeholder')"
              class="mt-1 font-mono"
              @input="error = null"
            />
          </div>
          <div>
            <Label>{{ t('auto_vc.guild_id') }} (optional)</Label>
            <Input
              v-model="guildId"
              type="text"
              :placeholder="t('auto_vc.guild_id_placeholder')"
              class="mt-1 font-mono"
            />
          </div>
        </div>
        <p class="text-sm text-muted-foreground">
          {{ t('auto_vc.id_hint') }}
        </p>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_vc.voice_settings') }}</CardTitle>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="flex items-center justify-between">
          <div>
            <Label>{{ t('auto_vc.self_mute') }}</Label>
            <p class="text-sm text-muted-foreground">{{ t('auto_vc.self_mute_desc') }}</p>
          </div>
          <Switch v-model="selfMute" />
        </div>
        <div class="flex items-center justify-between">
          <div>
            <Label>{{ t('auto_vc.self_deaf') }}</Label>
            <p class="text-sm text-muted-foreground">{{ t('auto_vc.self_deaf_desc') }}</p>
          </div>
          <Switch v-model="selfDeaf" />
        </div>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_vc.reconnect_settings') }}</CardTitle>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="flex items-center justify-between">
          <div>
            <Label>{{ t('auto_vc.auto_reconnect') }}</Label>
            <p class="text-sm text-muted-foreground">{{ t('auto_vc.auto_reconnect_desc') }}</p>
          </div>
          <Switch v-model="autoReconnect" />
        </div>
        <div class="grid grid-cols-2 gap-4">
          <div>
            <Label>{{ t('auto_vc.reconnect_delay') }} (s)</Label>
            <Input v-model.number="reconnectDelay" type="number" min="1" max="60" class="mt-1" />
          </div>
          <div>
            <Label>{{ t('auto_vc.afk_timeout') }} (min, 0 = disabled)</Label>
            <Input v-model.number="afkTimeout" type="number" min="0" max="1440" class="mt-1" />
          </div>
        </div>
      </CardContent>
    </Card>

    <Card>
      <CardHeader>
        <CardTitle>{{ t('auto_vc.status') }}</CardTitle>
      </CardHeader>
      <CardContent class="space-y-4">
        <div class="flex items-center gap-4">
          <div class="flex items-center gap-2">
            <span
              :class="[
                'h-3 w-3 rounded-full',
                isRunning ? 'bg-green-500' : 'bg-muted',
              ]"
            />
            <span class="font-medium">
              {{ isRunning ? t('auto_vc.connected') : t('auto_vc.disconnected') }}
            </span>
          </div>
          <div v-if="status" class="text-sm text-muted-foreground flex items-center gap-4">
            <span v-if="status.phase">{{ t('auto_vc.phase', { phase: status.phase }) }}</span>
            <span v-if="status.reconnectCount > 0">{{ t('auto_vc.reconnects', { count: status.reconnectCount }) }}</span>
            <span v-if="status.error" class="text-destructive">{{ status.error }}</span>
          </div>
        </div>

        <div class="flex gap-2 pt-2">
          <Button
            :disabled="loading || isRunning || !store.cdpAvailable"
            @click="handleStart"
            :class="{ 'opacity-50': loading || !store.cdpAvailable }"
          >
            <Loader2 v-if="loading" class="h-4 w-4 animate-spin mr-2" />
            <Mic v-else class="h-4 w-4 mr-2" />
            {{ t('auto_vc.start') }}
          </Button>
          <Button
            variant="destructive"
            :disabled="loading || !isRunning"
            @click="handleStop"
          >
            <MicOff class="h-4 w-4 mr-2" />
            {{ t('auto_vc.stop') }}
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

        <div v-if="!store.cdpAvailable && !isRunning" class="text-amber-500 text-sm flex items-center gap-2">
          <AlertCircle class="h-4 w-4" />
          {{ t('auto_vc.cdp_required') }}
        </div>
      </CardContent>
    </Card>

    <Card class="border-amber-500/50 bg-amber-500/5 dark:bg-amber-900/10">
      <CardContent class="flex items-start gap-3">
        <Info class="h-5 w-5 text-amber-500 shrink-0 mt-0.5" />
        <div class="text-sm text-amber-700 dark:text-amber-300">
          <p class="font-medium">{{ t('auto_vc.warning_title') }}</p>
          <p class="mt-1">{{ t('auto_vc.warning_desc') }}</p>
        </div>
      </CardContent>
    </Card>
  </div>
</template>