<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { api, documentTypes, type FilingRule, type Library, type Source } from './api'
import AppLink from './AppLink.vue'

const props = defineProps<{ libraries: Library[] }>()
const emit = defineEmits<{ error: [error: unknown] }>()

const rules = ref<FilingRule[]>([])
const archives = ref<Source[]>([])
const types = ref<string[]>([])
const fields = ref<string[]>([])
const preview = ref<Record<string, { title: string; path: string | null; blockers: string[] }[]>>({})
const admin = computed(() => props.libraries.filter((l) => l.role === 'admin'))
const blank = () => ({ library_id: admin.value[0]?.id ?? '', name: '', doc_type: '', dest_source_id: '', template: '', position: 0 })
const draft = ref(blank())

async function attempt(action: () => Promise<unknown>) {
  try {
    await action()
  } catch (e) {
    emit('error', e)
  }
}

async function load() {
  const [r, sources, t] = await Promise.all([
    api<FilingRule[]>('GET', '/filing-rules'),
    api<Source[]>('GET', '/sources'),
    documentTypes(),
  ])
  rules.value = r
  archives.value = sources.filter((s) => s.kind === 'archive')
  types.value = t.types
  fields.value = [...new Set(Object.values(t.fields).flatMap((f) => f.map((x) => x.name)))].sort()
}
onMounted(() => attempt(load))

const isAdmin = (libraryId: string) => admin.value.some((l) => l.id === libraryId)
const libraryName = (id: string) => props.libraries.find((l) => l.id === id)?.name ?? ''

const body = (r: { name: string; doc_type: string | null; dest_source_id: string; template: string; position: number }, enabled = true) => ({
  name: r.name,
  doc_type: r.doc_type || null,
  dest_source_id: r.dest_source_id,
  template: r.template,
  position: Number(r.position) || 0,
  enabled,
})

const create = () =>
  attempt(async () => {
    await api('POST', '/filing-rules', { library_id: draft.value.library_id, ...body(draft.value) })
    draft.value = blank()
    await load()
  })

const setEnabled = (r: FilingRule, enabled: boolean) =>
  attempt(async () => {
    await api('PATCH', `/filing-rules/${r.id}`, body(r, enabled))
    await load()
  })

const remove = (r: FilingRule) =>
  attempt(async () => {
    if (!confirm(`Delete rule "${r.name}"? Pending proposals from it are recomputed.`)) return
    await api('DELETE', `/filing-rules/${r.id}`)
    await load()
  })

const dryRun = (r: FilingRule) =>
  attempt(async () => {
    preview.value = { ...preview.value, [r.id]: await api('POST', `/filing-rules/${r.id}/dry-run`) }
  })
</script>

<template>
  <h1>Filing rules</h1>
  <p>
    Rules are tried in order; the first enabled rule for a document's type proposes its destination. Templates use
    folders separated by <code>/</code> and placeholders: <code>{year}</code>, <code>{month}</code>,
    <code>{date}</code>, <code>{document_type}</code>, <code>{title}</code>, <code>{original_name}</code> and
    the details <code v-for="f in fields" :key="f">{{ '{' + f + '}' }} </code>. The file extension is added automatically.
    Missing details block approval; nothing is guessed. <AppLink to="/inbox">Back to the inbox</AppLink>
  </p>

  <ul>
    <li v-for="r in rules" :key="r.id">
      <strong>{{ r.name }}</strong> <small>({{ libraryName(r.library_id) }}, #{{ r.position }}, v{{ r.version }})</small>:
      {{ r.doc_type ?? 'any type' }} → {{ r.dest_name }}/<code>{{ r.template }}</code>
      <em v-if="!r.enabled"> disabled</em>
      <template v-if="isAdmin(r.library_id)">
        <button type="button" @click="setEnabled(r, !r.enabled)">{{ r.enabled ? 'Disable' : 'Enable' }}</button>
        <button type="button" @click="dryRun(r)">Dry run</button>
        <button type="button" @click="remove(r)">Delete</button>
      </template>
      <ul v-if="preview[r.id]">
        <li v-if="!preview[r.id].length"><small>No inbox items of this type.</small></li>
        <li v-for="p in preview[r.id]" :key="p.title">
          {{ p.title }} → {{ p.path ?? '—' }}
          <small v-if="p.blockers.length" class="error"> ({{ p.blockers.join('; ') }})</small>
        </li>
      </ul>
    </li>
  </ul>
  <p v-if="!rules.length">No rules yet.</p>

  <form v-if="admin.length" @submit.prevent="create">
    <h2>New rule</h2>
    <label v-if="admin.length > 1">
      Library
      <select v-model="draft.library_id">
        <option v-for="l in admin" :key="l.id" :value="l.id">{{ l.name }}</option>
      </select>
    </label>
    <label>Name <input v-model="draft.name" required maxlength="200" /></label>
    <label>
      Document type
      <select v-model="draft.doc_type">
        <option value="">Any type</option>
        <option v-for="t in types" :key="t" :value="t">{{ t.replace(/_/g, ' ') }}</option>
      </select>
    </label>
    <label>
      Destination
      <select v-model="draft.dest_source_id" required>
        <option v-for="a in archives.filter((a) => a.library_id === draft.library_id)" :key="a.id" :value="a.id">
          {{ a.name }}
        </option>
      </select>
    </label>
    <label>
      Template
      <input v-model="draft.template" required maxlength="500" placeholder="Finances/{year}/{issuer}/{date} - {invoice_number}" />
    </label>
    <label>Order <input v-model="draft.position" type="number" /></label>
    <button>Add rule</button>
  </form>
</template>
