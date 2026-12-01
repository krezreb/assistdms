<script setup lang="ts">
import { computed, onMounted, ref, watch } from 'vue'
import { ApiError, api, connected, setCsrfToken, type Me } from './api'
import AppLink from './AppLink.vue'
import AskView from './AskView.vue'
import DocumentView from './DocumentView.vue'
import HistoryView from './HistoryView.vue'
import InboxView from './InboxView.vue'
import LibraryPanel from './LibraryPanel.vue'
import ModelsPanel from './ModelsPanel.vue'
import ReviewView from './ReviewView.vue'
import RulesView from './RulesView.vue'
import SearchView from './SearchView.vue'
import { platform } from './platform'
import { route } from './router'
import { clearSearch } from './search'

const me = ref<Me | null>(null)
const loading = ref(true)
const error = ref('')
const username = ref('')
const password = ref('')
const libraryName = ref('')

const view = computed(() => {
  const doc = route.value.path.match(/^\/documents\/([0-9a-f-]{36})$/)
  if (doc) return { name: 'document', id: doc[1], page: Number(route.value.query.get('page')) || 1 }
  if (route.value.path === '/search') return { name: 'search' }
  if (route.value.path === '/review') return { name: 'review' }
  if (route.value.path === '/ask') return { name: 'ask' }
  if (route.value.path === '/inbox') return { name: 'inbox' }
  if (route.value.path === '/inbox/history') return { name: 'history' }
  if (route.value.path === '/settings/filing-rules') return { name: 'rules' }
  return { name: 'home' }
})
watch(route, () => (error.value = ''))

function signedIn(user: Me) {
  me.value = user
  setCsrfToken(user.csrf_token)
}

/** Drops everything private held in memory (SPEC.md §11.2). */
function signedOut() {
  me.value = null
  setCsrfToken('')
  clearSearch()
}

function report(e: unknown) {
  if (e instanceof ApiError && e.status === 401) signedOut()
  if (e instanceof ApiError && e.status === 0) return // shown as the disconnected banner
  error.value = e instanceof Error ? e.message : String(e)
}

async function run(action: () => Promise<void>) {
  error.value = ''
  try {
    await action()
  } catch (e) {
    report(e)
  }
}

async function loadMe() {
  try {
    signedIn(await api<Me>('GET', '/me'))
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 401)) report(e)
  } finally {
    loading.value = false
  }
}

onMounted(loadMe)

const login = () =>
  run(async () => {
    signedIn(await api<Me>('POST', '/session', { username: username.value, password: password.value }))
    password.value = ''
  })

const logout = () =>
  run(async () => {
    await api('DELETE', '/session')
    signedOut()
  })

const createLibrary = () =>
  run(async () => {
    await api('POST', '/libraries', { name: libraryName.value })
    libraryName.value = ''
    signedIn(await api<Me>('GET', '/me'))
  })
</script>

<template>
  <header>
    <strong><AppLink to="/">AssistDMS</AppLink></strong>
    <nav v-if="me" aria-label="Main">
      <AppLink to="/">Libraries</AppLink>
      <AppLink to="/search">Search</AppLink>
      <AppLink to="/ask">Ask</AppLink>
      <AppLink to="/inbox">Inbox</AppLink>
      <AppLink to="/review">Review</AppLink>
    </nav>
    <span v-if="me">{{ me.username }} <button type="button" @click="logout">Log out</button></span>
  </header>
  <main>
    <p v-if="!connected" role="alert" class="offline">
      Disconnected from the AssistDMS server.
      <button type="button" @click="loadMe">Reconnect</button>
    </p>
    <p v-if="error" role="alert" class="error">{{ error }}</p>
    <p v-if="loading">Loading…</p>
    <template v-else-if="!me">
      <form v-if="connected" @submit.prevent="login">
        <h1>Sign in</h1>
        <label>Username <input v-model="username" autocomplete="username" required /></label>
        <label>
          Password
          <input v-model="password" type="password" autocomplete="current-password" required />
        </label>
        <button>Sign in</button>
      </form>
    </template>
    <DocumentView
      v-else-if="view.name === 'document'"
      :id="view.id!"
      :page="view.page!"
      :libraries="me.libraries"
      @error="report"
    />
    <SearchView v-else-if="view.name === 'search'" :libraries="me.libraries" @error="report" />
    <ReviewView v-else-if="view.name === 'review'" :libraries="me.libraries" @error="report" />
    <AskView v-else-if="view.name === 'ask'" :libraries="me.libraries" @error="report" />
    <InboxView v-else-if="view.name === 'inbox'" :libraries="me.libraries" @error="report" />
    <HistoryView v-else-if="view.name === 'history'" :libraries="me.libraries" @error="report" />
    <RulesView v-else-if="view.name === 'rules'" :libraries="me.libraries" @error="report" />
    <template v-else>
      <h1>Libraries</h1>
      <LibraryPanel v-for="lib in me.libraries" :key="lib.id" :library="lib" @error="report" />
      <p v-if="!me.libraries.length">You are not a member of any library yet.</p>
      <form v-if="me.is_admin" @submit.prevent="createLibrary">
        <label>New library <input v-model="libraryName" required maxlength="200" /></label>
        <button>Create</button>
      </form>
      <ModelsPanel v-if="me.is_admin" @error="report" />
    </template>
  </main>
  <footer>Platform: {{ platform.kind }}</footer>
</template>

<style>
:root {
  color-scheme: light dark;
  font-family: system-ui, sans-serif;
}
body {
  margin: 0 auto;
  max-width: 72rem;
  padding: 1rem;
}
header {
  display: flex;
  justify-content: space-between;
  align-items: center;
  gap: 1rem;
}
section {
  border-top: 1px solid color-mix(in srgb, currentColor 25%, transparent);
  margin-top: 1rem;
}
form,
label {
  display: grid;
  gap: 0.5rem;
  max-width: 20rem;
}
.error {
  color: #d33;
}
.offline {
  padding: 0.5rem;
  border: 1px solid currentColor;
}
nav {
  display: flex;
  gap: 1rem;
}
footer {
  margin-top: 2rem;
  font-size: 0.8rem;
  opacity: 0.7;
}
</style>
