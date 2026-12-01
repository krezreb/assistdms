<script setup lang="ts">
import { ref } from 'vue'
import { api, type Library, type SearchResponse } from './api'
import AppLink from './AppLink.vue'
import { search, snippetParts } from './search'

defineProps<{ libraries: Library[] }>()
const emit = defineEmits<{ error: [error: unknown] }>()
const busy = ref(false)

async function run(more = false) {
  busy.value = true
  try {
    const res = await api<SearchResponse>('POST', '/search', {
      query: search.query,
      mode: search.mode,
      library_ids: search.libraryId ? [search.libraryId] : null,
      cursor: more ? search.next : null,
    })
    search.results = more ? [...search.results, ...res.results] : res.results
    search.next = res.next_cursor
    search.used = res.mode
    search.warnings = res.warnings
    search.searched = true
  } catch (e) {
    emit('error', e)
  } finally {
    busy.value = false
  }
}
</script>

<template>
  <h1>Search</h1>
  <form role="search" @submit.prevent="run()">
    <label>
      Words or an identifier
      <input v-model="search.query" type="search" required maxlength="500" autofocus />
    </label>
    <label v-if="libraries.length > 1">
      Library
      <select v-model="search.libraryId">
        <option value="">All libraries</option>
        <option v-for="lib in libraries" :key="lib.id" :value="lib.id">{{ lib.name }}</option>
      </select>
    </label>
    <label>
      Match
      <select v-model="search.mode">
        <option value="hybrid">Words and meaning</option>
        <option value="keyword">Exact words only</option>
        <option value="semantic">Meaning only</option>
      </select>
    </label>
    <button :disabled="busy">Search</button>
  </form>

  <p v-for="w in search.warnings" :key="w" role="status" class="warning">{{ w }}</p>

  <p v-if="search.searched && !search.results.length">No documents match.</p>
  <ol class="results">
    <li v-for="hit in search.results" :key="hit.document_id">
      <AppLink :to="`/documents/${hit.document_id}?page=${hit.page}`">{{ hit.title }}</AppLink>
      <small>
        — page {{ hit.page }}<template v-if="hit.exact">, exact identifier match</template>
        <template v-else-if="!hit.matched.includes('keyword')">, similar meaning</template>
      </small>
      <p v-if="hit.snippet" class="snippet">
        <template v-for="(part, i) in snippetParts(hit.snippet)" :key="i">
          <mark v-if="part.mark">{{ part.text }}</mark>
          <template v-else>{{ part.text }}</template>
        </template>
      </p>
    </li>
  </ol>
  <button v-if="search.next" type="button" :disabled="busy" @click="run(true)">More results</button>
</template>

<style scoped>
.results li {
  margin-bottom: 0.75rem;
}
.warning {
  font-style: italic;
}
.snippet {
  margin: 0.25rem 0 0;
  white-space: pre-line;
}
</style>
