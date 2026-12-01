<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { api, type FilingOperation, type Library } from './api'
import AppLink from './AppLink.vue'

const props = defineProps<{ libraries: Library[] }>()
const emit = defineEmits<{ error: [error: unknown] }>()
const ops = ref<FilingOperation[]>([])

const canEdit = (libraryId: string) => {
  const role = props.libraries.find((l) => l.id === libraryId)?.role
  return role === 'admin' || role === 'editor'
}

async function attempt(action: () => Promise<unknown>) {
  try {
    await action()
  } catch (e) {
    emit('error', e)
  }
}

const load = () => attempt(async () => (ops.value = await api<FilingOperation[]>('GET', '/filing-operations')))
const act = (op: FilingOperation, action: 'undo' | 'retry') =>
  attempt(async () => {
    await api('POST', `/filing-operations/${op.id}/${action}`)
    await load()
  })

const label = (s: string) => s.replace(/_/g, ' ')
const when = (t: string) => new Date(t).toLocaleString()
onMounted(load)
</script>

<template>
  <h1>Filing history</h1>
  <p>
    <AppLink to="/inbox">Back to the inbox</AppLink> ·
    <button type="button" @click="load">Refresh</button>
  </p>
  <p v-if="!ops.length">Nothing filed yet.</p>
  <ul>
    <li v-for="op in ops" :key="op.id">
      <small>{{ when(op.created_at) }}</small>
      {{ op.kind === 'undo' ? 'Undo' : 'Filed' }}
      <AppLink :to="`/documents/${op.document_id}`">{{ op.title }}</AppLink>:
      {{ op.from_name }}/{{ op.from_path }} → {{ op.to_name }}/{{ op.to_path }}
      — <strong>{{ label(op.phase) }}</strong> <small>(approved by {{ op.approved_by }})</small>
      <template v-if="op.error"><br /><small>{{ op.error }}</small></template>
      <template v-if="canEdit(op.library_id)">
        <button v-if="op.can_undo" type="button" @click="act(op, 'undo')">Undo</button>
        <button v-if="op.phase === 'source_cleanup_pending'" type="button" @click="act(op, 'retry')">
          Retry removing the inbox copy
        </button>
      </template>
      <p v-if="op.phase === 'needs_reconciliation'" class="error">
        The filed file and the journal disagree. Check both folders; nothing will be changed automatically.
      </p>
    </li>
  </ul>
</template>

<style scoped>
button {
  margin-left: 0.5rem;
}
</style>
