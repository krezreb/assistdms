// Minimal history router: the current path and query, and navigation without reloads.
import { ref } from 'vue'

function current() {
  return { path: location.pathname, query: new URLSearchParams(location.search) }
}

export const route = ref(current())

export function navigate(to: string, replace = false) {
  if (replace) history.replaceState(null, '', to)
  else history.pushState(null, '', to)
  route.value = current()
  if (!replace) scrollTo(0, 0)
}

addEventListener('popstate', () => (route.value = current()))
