<script setup lang="ts">
import { computed, onMounted, ref } from 'vue'
import { api, documentTypes, type DocumentDetail, type DocumentTypes, type Fact, type Mention } from './api'

const props = defineProps<{ doc: DocumentDetail; canEdit: boolean }>()
const emit = defineEmits<{ changed: []; error: [error: unknown]; page: [page: number] }>()

const types = ref<DocumentTypes | null>(null)
const draft = ref({ field: '', value: '', currency: '', replaces: '' })
const fieldList = computed(() => (props.doc.doc_type ? types.value?.fields[props.doc.doc_type] ?? [] : []))
const label = (s: string) => s.replace(/_/g, ' ')

onMounted(async () => {
  try {
    types.value = await documentTypes()
  } catch (e) {
    emit('error', e)
  }
})

async function act(action: () => Promise<unknown>) {
  try {
    await action()
    emit('changed')
  } catch (e) {
    emit('error', e)
  }
}

const decide = (kind: 'facts' | 'mentions', item: Fact | Mention, decision: 'confirm' | 'reject') =>
  act(() => api('POST', `/${kind}/${item.id}/review`, { decision }))

function correct(f: Fact) {
  draft.value = { field: f.field, value: f.value, currency: f.currency ?? '', replaces: f.id }
}

const save = () =>
  act(async () => {
    const d = draft.value
    await api('POST', `/documents/${props.doc.id}/facts`, {
      field: d.field,
      value: d.value,
      currency: d.currency || null,
      replaces: d.replaces || null,
    })
    draft.value = { field: '', value: '', currency: '', replaces: '' }
  })
</script>

<template>
  <h2>Extracted details</h2>
  <p v-if="!doc.facts.length">None yet.</p>
  <table v-else class="facts">
    <tr v-for="f in doc.facts" :key="f.id" :class="f.review_status">
      <th scope="row">{{ label(f.field) }}</th>
      <td>
        {{ f.value }} {{ f.currency ?? '' }}
        <small v-if="f.origin === 'user'"> (entered by hand)</small>
        <br />
        <small v-if="f.page && f.quote">
          <a href="#" @click.prevent="emit('page', f.page)">p. {{ f.page }}</a>: “{{ f.quote }}”
        </small>
        <small v-if="f.origin === 'model' && !f.evidence_found" class="warn"> — not found in the text</small>
      </td>
      <td>
        <template v-if="canEdit && f.review_status === 'suggested'">
          <button type="button" @click="decide('facts', f, 'confirm')">Confirm</button>
          <button type="button" @click="decide('facts', f, 'reject')">Reject</button>
          <button type="button" @click="correct(f)">Correct</button>
        </template>
        <small v-else>{{ f.review_status }}</small>
      </td>
    </tr>
  </table>

  <form v-if="canEdit && fieldList.length" class="inline" @submit.prevent="save">
    <select v-model="draft.field" required aria-label="Field">
      <option value="" disabled>Field</option>
      <option v-for="f in fieldList" :key="f.name" :value="f.name">{{ label(f.name) }}</option>
    </select>
    <input v-model="draft.value" required aria-label="Value" placeholder="Value (dates YYYY-MM-DD, amounts 1234.50)" />
    <input v-model="draft.currency" aria-label="Currency" placeholder="EUR" maxlength="3" size="4" />
    <button>{{ draft.replaces ? 'Save correction' : 'Add' }}</button>
  </form>

  <h2>People and organizations</h2>
  <p v-if="!doc.mentions.length">None yet.</p>
  <ul>
    <li v-for="m in doc.mentions" :key="m.id" :class="m.review_status">
      <strong>{{ m.name }}</strong> <small>({{ m.kind }}<template v-if="m.role">, {{ label(m.role) }}</template>)</small>
      <template v-if="m.entity_name">
        → {{ m.entity_name }} <small>({{ m.entity_status }}, {{ m.match_reason }})</small>
      </template>
      <small v-if="!m.evidence_found" class="warn"> — not found in the text</small>
      <template v-if="canEdit && m.review_status === 'suggested'">
        <button type="button" @click="decide('mentions', m, 'confirm')">Confirm</button>
        <button type="button" @click="decide('mentions', m, 'reject')">Not this entity</button>
      </template>
      <small v-else> — {{ m.review_status }}</small>
    </li>
  </ul>
</template>

<style scoped>
.facts {
  border-collapse: collapse;
}
.facts th,
.facts td {
  text-align: left;
  vertical-align: top;
  padding: 0.25rem 0.5rem 0.25rem 0;
}
.rejected {
  text-decoration: line-through;
  opacity: 0.6;
}
.warn {
  color: #b60;
}
.inline {
  display: flex;
  flex-wrap: wrap;
  gap: 0.5rem;
  max-width: none;
}
</style>
