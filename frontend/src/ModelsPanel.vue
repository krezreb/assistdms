<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { api, type EmbeddingModel } from './api'

const emit = defineEmits<{ error: [error: unknown] }>()
const models = ref<EmbeddingModel[]>([])

async function attempt(action: () => Promise<void>) {
  try {
    await action()
  } catch (e) {
    emit('error', e)
  }
}

const load = () =>
  attempt(async () => {
    models.value = await api<EmbeddingModel[]>('GET', '/embedding-models')
  })
const activate = (m: EmbeddingModel) =>
  attempt(async () => {
    await api('POST', `/embedding-models/${m.id}/activate`)
    await load()
  })

onMounted(load)
</script>

<template>
  <section>
    <h2>Search models</h2>
    <p v-if="!models.length">
      No embedding model yet. Set <code>EMBED_MODEL</code> and pull it into Ollama; the worker then
      builds it. Word search works without one.
    </p>
    <ul>
      <li v-for="m in models" :key="m.id">
        <strong>{{ m.name }}</strong>
        <small> ({{ m.digest.slice(0, 19) }}, {{ m.dimensions }} dimensions)</small> — {{ m.status }},
        {{ m.covered }} of {{ m.total }} documents
        <button
          v-if="m.status !== 'active' && m.covered >= m.total"
          type="button"
          @click="activate(m)"
        >
          Use for search
        </button>
      </li>
    </ul>
    <button type="button" @click="load">Refresh</button>
  </section>
</template>
