<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { api, upload, type InboxItem, type Library, type Source } from './api'
import AppLink from './AppLink.vue'

const props = defineProps<{ libraries: Library[] }>()
const emit = defineEmits<{ error: [error: unknown] }>()

const inboxes = ref<Source[]>([])
const archives = ref<Source[]>([])
const items = ref<Record<string, InboxItem[]>>({})
const selected = ref<Set<string>>(new Set())
const editing = ref<{ item: string; dest: string; path: string } | null>(null)
const done = ref('')

const role = (libraryId: string) => props.libraries.find((l) => l.id === libraryId)?.role
const canEdit = (s: Source) => role(s.library_id) === 'admin' || role(s.library_id) === 'editor'
const libraryName = (id: string) => props.libraries.find((l) => l.id === id)?.name ?? ''
const approvable = (inbox: Source, i: InboxItem) =>
  !inbox.filing_paused &&
  i.state === 'awaiting_review' &&
  i.proposal?.status === 'proposed' &&
  i.proposal.path !== null &&
  i.proposal.blockers.length === 0

async function attempt(action: () => Promise<unknown>) {
  try {
    await action()
  } catch (e) {
    emit('error', e)
  }
}

async function load() {
  const sources = await api<Source[]>('GET', '/sources')
  inboxes.value = sources.filter((s) => s.kind === 'inbox')
  archives.value = sources.filter((s) => s.kind === 'archive')
  const lists = await Promise.all(inboxes.value.map((s) => api<InboxItem[]>('GET', `/inboxes/${s.id}/items`)))
  items.value = Object.fromEntries(inboxes.value.map((s, n) => [s.id, lists[n]]))
}

const refresh = () => attempt(load)
onMounted(refresh)

const decide = (i: InboxItem, decision: 'approve' | 'reject') =>
  attempt(async () => {
    await api('POST', `/filing-proposals/${i.proposal!.id}/decision`, { decision, version: i.proposal!.version })
    await load()
  })

/** Approves each selected item on its own; stale or blocked ones are skipped and reported. */
const approveSelected = () =>
  attempt(async () => {
    const all = Object.values(items.value).flat()
    let ok = 0
    const skipped: string[] = []
    for (const id of selected.value) {
      const i = all.find((x) => x.id === id)
      if (!i?.proposal) continue
      try {
        await api('POST', `/filing-proposals/${i.proposal.id}/decision`, { decision: 'approve', version: i.proposal.version })
        ok++
      } catch (e) {
        skipped.push(`${i.title}: ${e instanceof Error ? e.message : e}`)
      }
    }
    selected.value = new Set()
    done.value = `${ok} approved.` + (skipped.length ? ` Skipped: ${skipped.join('; ')}` : '')
    await load()
  })

const regenerate = (i: InboxItem) =>
  attempt(async () => {
    await api('POST', `/inbox-items/${i.id}/proposals`)
    await load()
  })

function startEdit(i: InboxItem, inbox: Source) {
  const dest = i.proposal?.dest_source_id ?? archives.value.find((a) => a.library_id === inbox.library_id)?.id ?? ''
  editing.value = { item: i.id, dest, path: i.proposal?.path ?? i.rel_path }
}

const saveEdit = (i: InboxItem) =>
  attempt(async () => {
    const e = editing.value!
    await api('PATCH', `/filing-proposals/${i.proposal!.id}`, {
      version: i.proposal!.version,
      dest_source_id: e.dest,
      path: e.path,
    })
    editing.value = null
    await load()
  })

const setPaused = (inbox: Source, paused: boolean) =>
  attempt(async () => {
    await api('PATCH', `/inboxes/${inbox.id}`, { filing_paused: paused })
    await load()
  })

const uploadFiles = (inbox: Source, event: Event) =>
  attempt(async () => {
    const input = event.target as HTMLInputElement
    for (const file of Array.from(input.files ?? [])) await upload(inbox.id, file)
    input.value = ''
    await load()
  })

function toggle(id: string, on: boolean) {
  const next = new Set(selected.value)
  if (on) next.add(id)
  else next.delete(id)
  selected.value = next
}

const label = (s: string) => s.replace(/_/g, ' ')
</script>

<template>
  <h1>Inbox</h1>
  <p>
    Each new file gets a proposed destination from your filing rules. Nothing moves until you approve the exact
    path shown. <AppLink to="/inbox/history">Filing history</AppLink> ·
    <AppLink to="/settings/filing-rules">Filing rules</AppLink>
  </p>
  <p v-if="done" role="status">{{ done }}</p>
  <p>
    <button type="button" @click="refresh">Refresh</button>
    <button v-if="selected.size" type="button" @click="approveSelected">Approve {{ selected.size }} selected</button>
  </p>
  <p v-if="!inboxes.length">No inbox sources yet. An admin adds one under Libraries.</p>

  <section v-for="inbox in inboxes" :key="inbox.id">
    <h2>{{ libraryName(inbox.library_id) }}: {{ inbox.name }}</h2>
    <p>
      <strong v-if="inbox.filing_paused">Filing is paused.</strong>
      <template v-if="role(inbox.library_id) === 'admin'">
        <button v-if="inbox.filing_paused" type="button" @click="setPaused(inbox, false)">Resume filing</button>
        <button v-else type="button" @click="setPaused(inbox, true)">Pause filing</button>
      </template>
      <label v-if="canEdit(inbox)" class="inline">
        Upload
        <input type="file" multiple accept=".pdf,.jpg,.jpeg,.png,.tif,.tiff" @change="uploadFiles(inbox, $event)" />
      </label>
    </p>
    <p v-if="!items[inbox.id]?.length">Empty.</p>
    <ul class="items">
      <li v-for="i in items[inbox.id]" :key="i.id">
        <input
          v-if="canEdit(inbox) && approvable(inbox, i)"
          type="checkbox"
          :aria-label="`Select ${i.title}`"
          :checked="selected.has(i.id)"
          @change="toggle(i.id, ($event.target as HTMLInputElement).checked)"
        />
        <AppLink :to="`/documents/${i.document_id}`">{{ i.title }}</AppLink>
        <small> {{ i.rel_path }} · {{ label(i.state) }}<template v-if="i.extraction_status === 'pending'"> · reading</template></small>

        <div v-if="i.proposal && !['filed', 'superseded'].includes(i.state)">
          <template v-if="i.proposal.path">
            → <strong>{{ i.proposal.dest_name }}: {{ i.proposal.path }}</strong>
            <small v-if="i.proposal.origin === 'user'"> (edited)</small>
          </template>
          <ul v-if="i.proposal.blockers.length" class="error">
            <li v-for="b in i.proposal.blockers" :key="b">{{ b }}</li>
          </ul>
          <small v-if="i.proposal.notes.length">{{ i.proposal.notes.join(' · ') }}</small>
          <p v-if="canEdit(inbox)" class="actions">
            <button v-if="approvable(inbox, i)" type="button" @click="decide(i, 'approve')">Approve</button>
            <button
              v-if="i.state === 'awaiting_review' && i.proposal.status === 'proposed'"
              type="button"
              @click="startEdit(i, inbox)"
            >
              Edit destination
            </button>
            <button
              v-if="i.state === 'awaiting_review' && i.proposal.status === 'proposed'"
              type="button"
              @click="decide(i, 'reject')"
            >
              Leave in inbox
            </button>
            <button v-if="['awaiting_review', 'rejected', 'failed'].includes(i.state)" type="button" @click="regenerate(i)">
              New proposal
            </button>
          </p>
          <form v-if="editing?.item === i.id" @submit.prevent="saveEdit(i)">
            <label>
              Destination
              <select v-model="editing.dest" required>
                <option v-for="a in archives.filter((a) => a.library_id === inbox.library_id)" :key="a.id" :value="a.id">
                  {{ a.name }}
                </option>
              </select>
            </label>
            <label>Folder and file name <input v-model="editing.path" required maxlength="400" /></label>
            <button>Save</button>
            <button type="button" @click="editing = null">Cancel</button>
          </form>
        </div>
        <p v-if="i.operation && i.operation.phase !== 'completed'">
          <small>
            {{ i.operation.kind === 'undo' ? 'Undo' : 'Filing' }}: {{ label(i.operation.phase) }}
            <template v-if="i.operation.error"> — {{ i.operation.error }}</template>
          </small>
        </p>
      </li>
    </ul>
  </section>
</template>

<style scoped>
.items > li {
  margin-bottom: 0.75rem;
}
.inline {
  display: inline-flex;
  max-width: none;
  margin-left: 0.5rem;
}
.items small {
  margin-left: 0.5rem;
}
.actions {
  display: flex;
  gap: 0.5rem;
  flex-wrap: wrap;
}
</style>
