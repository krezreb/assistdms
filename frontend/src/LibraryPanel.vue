<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { api, upload, type DocumentRow, type Library, type Source } from './api'
import AppLink from './AppLink.vue'
import FolderPicker from './FolderPicker.vue'

const props = defineProps<{ library: Library }>()
const emit = defineEmits<{ error: [error: unknown] }>()

const sources = ref<Source[]>([])
const documents = ref<DocumentRow[]>([])
const draft = ref({ name: '', kind: 'archive', path: '' })
const canEdit = props.library.role !== 'viewer'
const isAdmin = props.library.role === 'admin'
const query = `?library_id=${props.library.id}`

async function attempt(action: () => Promise<unknown>) {
  try {
    await action()
  } catch (e) {
    emit('error', e)
  }
}

const refresh = () =>
  attempt(async () => {
    ;[sources.value, documents.value] = await Promise.all([
      api<Source[]>('GET', `/sources${query}`),
      api<DocumentRow[]>('GET', `/documents${query}`),
    ])
  })

const scan = (source: Source) => attempt(() => api('POST', `/sources/${source.id}/scan`))

const removeSource = (source: Source) =>
  confirm(
    `Remove the source "${source.name}"?\n\nIts files stay on disk. Documents found only in this source leave the library, with their text, details and reviews; adding the folder again starts over.`,
  ) &&
  attempt(async () => {
    await api('DELETE', `/sources/${source.id}`)
    await refresh()
  })

const addSource = () =>
  attempt(async () => {
    await api('POST', '/sources', { library_id: props.library.id, ...draft.value })
    draft.value = { name: '', kind: 'archive', path: '' }
    await refresh()
  })

const uploadFiles = (source: Source, event: Event) =>
  attempt(async () => {
    const input = event.target as HTMLInputElement
    for (const file of Array.from(input.files ?? [])) await upload(source.id, file)
    input.value = ''
    await refresh()
  })

onMounted(async () => {
  await refresh()
})

function scanStatus(s: Source) {
  if (!s.last_scan_status) return 'not scanned yet'
  if (s.last_scan_error) return `${s.last_scan_status}: ${s.last_scan_error}`
  return s.last_scan_status
}
</script>

<template>
  <section>
    <h2>{{ library.name }} <small>({{ library.role }})</small></h2>
    <button type="button" @click="refresh">Refresh</button>

    <h3>Sources</h3>
    <p v-if="!sources.length">No sources yet.</p>
    <ul>
      <li v-for="s in sources" :key="s.id">
        <strong>{{ s.name }}</strong> ({{ s.kind }}, {{ s.path ? `${s.mount}/${s.path}` : s.mount }}) —
        {{ s.available }} files, {{ s.missing }} missing — {{ scanStatus(s) }}
        <button v-if="canEdit" type="button" @click="scan(s)">Scan now</button>
        <button v-if="isAdmin" type="button" @click="removeSource(s)">Remove</button>
        <label v-if="canEdit && s.kind === 'inbox'">
          Upload to {{ s.name }}
          <input type="file" multiple accept=".pdf,.jpg,.jpeg,.png,.tif,.tiff" @change="uploadFiles(s, $event)" />
        </label>
      </li>
    </ul>

    <form v-if="isAdmin" @submit.prevent="addSource">
      <h3>Add source</h3>
      <FolderPicker v-model="draft.path" :library-id="library.id" @error="emit('error', $event)" />
      <label>
        Kind
        <select v-model="draft.kind">
          <option value="archive">Archive (read-only)</option>
          <option value="inbox">Inbox</option>
        </select>
      </label>
      <label>
        Name
        <input v-model="draft.name" maxlength="200" :placeholder="draft.path.split('/').filter(Boolean).pop() ?? ''" />
      </label>
      <button :disabled="!draft.path">Add source</button>
    </form>

    <h3>Documents</h3>
    <p v-if="!documents.length">No documents yet.</p>
    <ul>
      <li v-for="d in documents" :key="d.id">
        <AppLink :to="`/documents/${d.id}`">{{ d.title }}</AppLink>
        <small>
          {{ d.mime }}, {{ Math.ceil(d.size_bytes / 1024) }} KiB<template v-if="d.page_count">, {{ d.page_count }} page(s)</template>
          <template v-if="d.extraction_status !== 'done'"> — text {{ d.extraction_status }}</template>
        </small>
        <strong v-if="!d.available"> — original missing</strong>
      </li>
    </ul>
  </section>
</template>
