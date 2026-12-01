// Search state outlives the search page so "back" from a document keeps the results. It is
// kept in memory only (not in the URL or storage) and cleared on logout (SPEC.md §11.1).
import { reactive } from 'vue'
import type { SearchHit, SearchMode } from './api'

export const search = reactive({
  query: '',
  libraryId: '',
  mode: 'hybrid' as SearchMode,
  used: 'hybrid' as SearchMode,
  warnings: [] as string[],
  results: [] as SearchHit[],
  next: null as string | null,
  searched: false,
})

export function clearSearch() {
  Object.assign(search, {
    query: '',
    libraryId: '',
    mode: 'hybrid',
    used: 'hybrid',
    warnings: [],
    results: [],
    next: null,
    searched: false,
  })
}

/** Splits a snippet into plain and highlighted parts, for rendering without v-html. */
export function snippetParts(snippet: string): { text: string; mark: boolean }[] {
  return snippet.split('').flatMap((chunk, i) => {
    if (i === 0) return [{ text: chunk, mark: false }]
    const [marked, rest = ''] = chunk.split('')
    return [
      { text: marked, mark: true },
      { text: rest, mark: false },
    ]
  })
}
