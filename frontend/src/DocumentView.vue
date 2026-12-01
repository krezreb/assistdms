<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ApiError, api, documentTypes, type DocumentDetail, type Library, type PageText } from './api'
import SuggestionsPanel from './SuggestionsPanel.vue'
import { navigate } from './router'

const props = defineProps<{ id: string; page: number; libraries: Library[] }>()
const emit = defineEmits<{ error: [error: unknown] }>()

const doc = ref<DocumentDetail | null>(null)
const pageText = ref<PageText | null>(null)
const form = ref({ title: '', document_date: '', doc_type: '', tags: '', notes: '', language: '', summary: '' })
const types = ref<string[]>([])
documentTypes().then((t) => (types.value = t.types), () => {})
const saved = ref('')

const role = computed(() => props.libraries.find((l) => l.id === doc.value?.library_id)?.role)
const canEdit = computed(() => role.value === 'admin' || role.value === 'editor')
/** Shown next to metadata the analysis set and no user has changed. */
const fromAnalysis = (field: string) =>
  doc.value?.analysis?.status === 'complete' && !doc.value.user_fields.includes(field) ? '(from analysis)' : ''
const isImage = computed(() => doc.value?.mime === 'image/jpeg' || doc.value?.mime === 'image/png')
const pages = computed(() => doc.value?.page_count ?? 0)
// API path of the current revision; images load it from /api/v1 directly.
const revision = computed(() => `/documents/${props.id}/revisions/${doc.value?.revision_id}`)
const base = computed(() => `/api/v1${revision.value}`)

const STATUS: Record<string, string> = {
  pending: 'Text extraction is pending.',
  done: 'Text extracted.',
  partial: 'Text extracted with problems.',
  failed: 'Text extraction failed.',
}

async function attempt(action: () => Promise<void>) {
  try {
    await action()
  } catch (e) {
    emit('error', e)
  }
}

function fill(d: DocumentDetail) {
  doc.value = d
  form.value = {
    title: d.title,
    document_date: d.document_date ?? '',
    doc_type: d.doc_type ?? '',
    tags: d.tags.join(', '),
    notes: d.notes ?? '',
    language: d.language ?? '',
    summary: d.summary ?? '',
  }
}

const load = () => attempt(async () => fill(await api<DocumentDetail>('GET', `/documents/${props.id}`)))

async function loadPage() {
  pageText.value = null
  if (!doc.value || props.page > pages.value) return
  await attempt(async () => {
    pageText.value = await api<PageText>('GET', `${revision.value}/pages/${props.page}`)
  })
}

watch(() => props.id, load, { immediate: true })
watch([() => props.page, doc], loadPage)

function goToPage(n: number) {
  navigate(`/documents/${props.id}?page=${n}`, true)
}

const save = () =>
  attempt(async () => {
    saved.value = ''
    try {
      const body = {
        title: form.value.title,
        document_date: form.value.document_date || null,
        doc_type: form.value.doc_type || null,
        tags: form.value.tags.split(',').map((t) => t.trim()).filter(Boolean),
        notes: form.value.notes || null,
        language: form.value.language || null,
        summary: form.value.summary || null,
      }
      const headers = { 'If-Match': `"${doc.value!.version}"` }
      fill(await api<DocumentDetail>('PATCH', `/documents/${props.id}`, body, headers))
      saved.value = 'Saved.'
    } catch (e) {
      if (e instanceof ApiError && e.status === 412) {
        throw new ApiError(412, 'Someone else changed this document. Reload it, then edit again.')
      }
      throw e
    }
  })

const reprocess = () =>
  attempt(async () => {
    await api('POST', `/documents/${props.id}/reprocess`)
    await load()
  })
</script>

<template>
  <p v-if="!doc">Loading…</p>
  <div v-else class="document">
    <section class="viewer" aria-label="Original">
      <img v-if="isImage" :src="`${base}/original?inline=true`" :alt="`${doc.title}, original image`" />
      <template v-else-if="pages">
        <nav class="pager" aria-label="Pages">
          <button type="button" :disabled="page <= 1" @click="goToPage(page - 1)">Previous</button>
          <span>Page {{ page }} of {{ pages }}</span>
          <button type="button" :disabled="page >= pages" @click="goToPage(page + 1)">Next</button>
        </nav>
        <img :src="`${base}/pages/${page}/preview`" :alt="`${doc.title}, page ${page}`" />
      </template>
      <p v-else>No preview is available.</p>
    </section>

    <section class="details" aria-label="Details">
      <h1>{{ doc.title }}</h1>
      <p>
        {{ STATUS[doc.extraction_status] }}
        <template v-if="doc.extraction_message">{{ doc.extraction_message }}</template>
        <template v-if="doc.extraction_job === 'queued' || doc.extraction_job === 'retry_wait'">
          Processing is queued.
        </template>
      </p>
      <p v-if="doc.analysis_job === 'queued' || doc.analysis_job === 'running' || doc.analysis_job === 'retry_wait'">
        Analysis is in progress.
      </p>
      <p v-else-if="doc.analysis?.status === 'invalid_output'">Analysis failed: the model's answer was not usable.</p>
      <p v-else-if="doc.analysis">
        <small>
          Analyzed by {{ doc.analysis.model }}
          <template v-if="doc.analysis.pages_analyzed < doc.analysis.page_count">
            (first {{ doc.analysis.pages_analyzed }} of {{ doc.analysis.page_count }} pages)
          </template>.
          Suggestions need review; your own edits are never overwritten.
        </small>
      </p>
      <p v-if="doc.summary">{{ doc.summary }}</p>
      <p v-if="!doc.available"><strong>The original is missing from its source folder.</strong></p>
      <p class="actions">
        <a v-if="doc.available" :href="`${base}/original`" download>Download original</a>
        <button v-if="canEdit" type="button" @click="reprocess">Extract text again</button>
      </p>

      <form v-if="canEdit" @submit.prevent="save">
        <label>Title <small>{{ fromAnalysis('title') }}</small><input v-model="form.title" required maxlength="200" /></label>
        <label>Date <small>{{ fromAnalysis('document_date') }}</small><input v-model="form.document_date" type="date" /></label>
        <label>Type <small>{{ fromAnalysis('doc_type') }}</small><input v-model="form.doc_type" maxlength="100" list="doc-types" placeholder="e.g. invoice" /></label>
        <datalist id="doc-types">
          <option v-for="t in types" :key="t" :value="t" />
        </datalist>
        <label>Language <input v-model="form.language" maxlength="50" /></label>
        <label>Summary <textarea v-model="form.summary" rows="2" maxlength="2000"></textarea></label>
        <label>Tags <input v-model="form.tags" placeholder="comma, separated" /></label>
        <label>Notes <textarea v-model="form.notes" rows="3" maxlength="10000"></textarea></label>
        <button>Save</button>
        <span role="status">{{ saved }}</span>
      </form>
      <dl v-else>
        <dt>Date</dt>
        <dd>{{ doc.document_date ?? '—' }}</dd>
        <dt>Type</dt>
        <dd>{{ doc.doc_type ?? '—' }}</dd>
        <dt>Tags</dt>
        <dd>{{ doc.tags.join(', ') || '—' }}</dd>
        <dt>Notes</dt>
        <dd>{{ doc.notes ?? '—' }}</dd>
      </dl>

      <SuggestionsPanel :doc="doc" :can-edit="canEdit" @changed="load" @error="emit('error', $event)" @page="goToPage" />

      <details v-if="pageText">
        <summary>
          Text of page {{ pageText.page_no }}
          <small v-if="pageText.method === 'ocr'">
            (OCR, confidence {{ Math.round(pageText.ocr_confidence ?? 0) }}%)
          </small>
        </summary>
        <pre>{{ pageText.text || 'No readable text on this page.' }}</pre>
      </details>

      <h2>Locations</h2>
      <ul>
        <li v-for="l in doc.locations" :key="l.source_name + l.rel_path">
          {{ l.source_name }}: {{ l.rel_path }}<strong v-if="l.state === 'missing'"> (missing)</strong>
        </li>
      </ul>
    </section>
  </div>
</template>

<style scoped>
.document {
  display: grid;
  gap: 1rem;
}
@media (min-width: 60rem) {
  .document {
    grid-template-columns: 3fr 2fr;
  }
}
.viewer img {
  max-width: 100%;
  border: 1px solid color-mix(in srgb, currentColor 25%, transparent);
}
.actions {
  display: flex;
  gap: 1rem;
  align-items: center;
}
.pager {
  display: flex;
  gap: 0.5rem;
  align-items: center;
  margin-bottom: 0.5rem;
}
pre {
  white-space: pre-wrap;
  font: inherit;
}
</style>
