<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { api, type Fact, type Library, type Mention } from './api'
import AppLink from './AppLink.vue'

const props = defineProps<{ libraries: Library[] }>()
const emit = defineEmits<{ error: [error: unknown] }>()
type Row = { title: string; library_id: string }
const facts = ref<(Fact & Row)[]>([])
const mentions = ref<(Mention & Row)[]>([])
const loaded = ref(false)

const canEdit = (libraryOf: string) => {
  const role = props.libraries.find((l) => l.id === libraryOf)?.role
  return role === 'admin' || role === 'editor'
}

async function load() {
  try {
    const res = await api<{ facts: (Fact & Row)[]; mentions: (Mention & Row)[] }>('GET', '/review')
    facts.value = res.facts
    mentions.value = res.mentions
    loaded.value = true
  } catch (e) {
    emit('error', e)
  }
}

async function decide(kind: 'facts' | 'mentions', id: string, decision: 'confirm' | 'reject') {
  try {
    await api('POST', `/${kind}/${id}/review`, { decision })
    await load()
  } catch (e) {
    emit('error', e)
  }
}

const label = (s: string) => s.replace(/_/g, ' ')
onMounted(load)
</script>

<template>
  <h1>Review</h1>
  <p>Suggestions from document analysis. Confirmed values are kept when documents are processed again; rejected ones are not suggested again.</p>
  <p v-if="loaded && !facts.length && !mentions.length">Nothing to review.</p>

  <h2 v-if="facts.length">Details</h2>
  <ul>
    <li v-for="f in facts" :key="f.id">
      <AppLink :to="`/documents/${f.document_id}${f.page ? `?page=${f.page}` : ''}`">{{ f.title }}</AppLink>:
      {{ label(f.field) }} = <strong>{{ f.value }} {{ f.currency ?? '' }}</strong>
      <small v-if="!f.evidence_found"> (not found in the text)</small>
      <template v-if="canEdit(f.library_id)">
        <button type="button" @click="decide('facts', f.id, 'confirm')">Confirm</button>
        <button type="button" @click="decide('facts', f.id, 'reject')">Reject</button>
      </template>
    </li>
  </ul>

  <h2 v-if="mentions.length">People and organizations</h2>
  <ul>
    <li v-for="m in mentions" :key="m.id">
      <AppLink :to="`/documents/${m.document_id}`">{{ m.title }}</AppLink>:
      <strong>{{ m.name }}</strong> ({{ m.kind }}<template v-if="m.role">, {{ label(m.role) }}</template>)
      → {{ m.entity_name }} <small>({{ m.match_reason }})</small>
      <template v-if="canEdit(m.library_id)">
        <button type="button" @click="decide('mentions', m.id, 'confirm')">Confirm</button>
        <button type="button" @click="decide('mentions', m.id, 'reject')">Not this entity</button>
      </template>
    </li>
  </ul>
</template>
