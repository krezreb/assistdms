<script setup lang="ts">
import { computed, onBeforeUnmount, ref } from 'vue'
import { askStream, type Evidence, type Library } from './api'
import AppLink from './AppLink.vue'

defineProps<{ libraries: Library[] }>()
const emit = defineEmits<{ error: [error: unknown] }>()

// Held in this component only: questions and answers are never stored or put in the URL.
const question = ref('')
const library = ref('')
const running = ref(false)
const answer = ref('')
const evidence = ref<Evidence[]>([])
const tool = ref<any>(null)
const warnings = ref<string[]>([])
const done = ref<any>(null)
let controller: AbortController | null = null

const invalid = computed(() => new Set<string>(done.value?.invalid_citations ?? []))
/** Answer text split into plain parts and citation markers. */
const parts = computed(() =>
  answer.value.split(/(\[E\d+\])/).map((text) => {
    const id = text.match(/^\[(E\d+)\]$/)?.[1]
    return { text, evidence: id ? evidence.value.find((e) => e.id === id) : undefined, id }
  }),
)
const link = (e: Evidence) => `/documents/${e.document_id}?page=${e.page}`

async function submit() {
  controller?.abort()
  controller = new AbortController()
  answer.value = ''
  evidence.value = []
  tool.value = null
  warnings.value = []
  done.value = null
  running.value = true
  try {
    const body = { question: question.value, library_ids: library.value ? [library.value] : undefined }
    await askStream(
      body,
      (name, data) => {
        if (name === 'delta') answer.value += data.text
        else if (name === 'citation') evidence.value.push(data)
        else if (name === 'tool_result') tool.value = data
        else if (name === 'warning') warnings.value.push(data.message)
        else if (name === 'completed') done.value = data
        else if (name === 'error') warnings.value.push(data.message)
      },
      controller.signal,
    )
  } catch (e) {
    emit('error', e)
  } finally {
    running.value = false
  }
}

function stop() {
  controller?.abort()
  running.value = false
}

onBeforeUnmount(stop)
const ms = (n: number | null | undefined) => (n == null ? '—' : `${(n / 1000).toFixed(1)} s`)
</script>

<template>
  <h1>Ask</h1>
  <p>
    Answers come from a local model, using only your documents. Every statement should cite a page; totals and
    counts are computed by AssistDMS, not the model. Questions are not saved.
  </p>
  <form class="ask" @submit.prevent="submit">
    <label>
      Question
      <textarea v-model="question" rows="2" maxlength="1000" required placeholder="How much did we pay for heating oil in 2025?"></textarea>
    </label>
    <label v-if="libraries.length > 1">
      Library
      <select v-model="library">
        <option value="">All my libraries</option>
        <option v-for="l in libraries" :key="l.id" :value="l.id">{{ l.name }}</option>
      </select>
    </label>
    <p>
      <button :disabled="running">Ask</button>
      <button v-if="running" type="button" @click="stop">Stop</button>
    </p>
  </form>

  <p v-if="running && !answer" role="status">Thinking… (on a CPU this can take a minute)</p>
  <section v-if="answer" aria-live="polite">
    <h2>Answer</h2>
    <p class="answer">
      <template v-for="(p, n) in parts" :key="n">
        <AppLink v-if="p.evidence && !invalid.has(p.id!)" :to="link(p.evidence)" :title="`${p.evidence.title}, page ${p.evidence.page}`">{{ p.text }}</AppLink>
        <s v-else-if="p.id" title="This citation does not match any evidence">{{ p.text }}</s>
        <template v-else>{{ p.text }}</template>
      </template>
    </p>
  </section>
  <ul v-if="warnings.length" class="error">
    <li v-for="w in warnings" :key="w">{{ w }}</li>
  </ul>

  <section v-if="tool">
    <h2>Computed by AssistDMS</h2>
    <template v-if="tool.tool === 'sum_invoice_totals'">
      <p v-if="!tool.by_currency.length">No invoice totals match.</p>
      <ul>
        <li v-for="t in tool.by_currency" :key="t.currency">
          <strong>{{ t.total }} {{ t.currency }}</strong> from {{ t.invoices }} invoice(s)
        </li>
      </ul>
      <p v-if="tool.without_total.length">Without a usable total: {{ tool.without_total.join(', ') }}</p>
      <p v-if="tool.duplicates_skipped.length">Counted once (duplicates): {{ tool.duplicates_skipped.join(', ') }}</p>
    </template>
    <p v-else><strong>{{ tool.count }}</strong> matching document(s)<template v-if="tool.not_listed">, {{ tool.listed.length }} listed</template>.</p>
    <ul v-if="tool.coverage.length">
      <li v-for="c in tool.coverage" :key="c"><small>{{ c }}</small></li>
    </ul>
  </section>

  <section v-if="evidence.length">
    <h2>Evidence</h2>
    <ol class="evidence">
      <li v-for="e in evidence" :key="e.id">
        <strong>[{{ e.id }}]</strong> <AppLink :to="link(e)">{{ e.title }}, page {{ e.page }}</AppLink>
        <br /><small>{{ e.excerpt }}</small>
      </li>
    </ol>
  </section>
  <p v-if="done?.time_to_first_token_ms != null">
    <small>
      First words after {{ ms(done.time_to_first_token_ms) }}, {{ done.tokens_per_second ?? '—' }} tokens/s, total
      {{ ms(done.elapsed_ms) }}.
    </small>
  </p>
</template>

<style scoped>
.ask,
.ask label {
  max-width: 40rem;
}
.answer {
  white-space: pre-wrap;
}
.evidence {
  list-style: none;
  padding-left: 0;
}
.evidence li {
  margin-bottom: 0.5rem;
}
</style>
