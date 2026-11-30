<script setup lang="ts">
import { onMounted, ref } from 'vue'
import { ApiError, api, setCsrfToken, type Me } from './api'
import LibraryPanel from './LibraryPanel.vue'
import { platform } from './platform'

const me = ref<Me | null>(null)
const loading = ref(true)
const error = ref('')
const username = ref('')
const password = ref('')
const libraryName = ref('')

function signedIn(user: Me) {
  me.value = user
  setCsrfToken(user.csrf_token)
}

function signedOut() {
  me.value = null
  setCsrfToken('')
}

async function run(action: () => Promise<void>) {
  error.value = ''
  try {
    await action()
  } catch (e) {
    if (e instanceof ApiError && e.status === 401) signedOut()
    error.value = e instanceof Error ? e.message : String(e)
  }
}

onMounted(async () => {
  try {
    signedIn(await api<Me>('GET', '/me'))
  } catch (e) {
    if (!(e instanceof ApiError && e.status === 401)) error.value = String(e)
  } finally {
    loading.value = false
  }
})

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
    <strong>AssistDMS</strong>
    <span v-if="me">{{ me.username }} <button type="button" @click="logout">Log out</button></span>
  </header>
  <main>
    <p v-if="error" role="alert" class="error">{{ error }}</p>
    <p v-if="loading">Loading…</p>
    <form v-else-if="!me" @submit.prevent="login">
      <h1>Sign in</h1>
      <label>Username <input v-model="username" autocomplete="username" required /></label>
      <label>
        Password
        <input v-model="password" type="password" autocomplete="current-password" required />
      </label>
      <button>Sign in</button>
    </form>
    <template v-else>
      <h1>Libraries</h1>
      <LibraryPanel v-for="lib in me.libraries" :key="lib.id" :library="lib" @error="error = $event" />
      <p v-if="!me.libraries.length">You are not a member of any library yet.</p>
      <form v-if="me.is_admin" @submit.prevent="createLibrary">
        <label>New library <input v-model="libraryName" required maxlength="200" /></label>
        <button>Create</button>
      </form>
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
  max-width: 40rem;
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
footer {
  margin-top: 2rem;
  font-size: 0.8rem;
  opacity: 0.7;
}
</style>
