<script setup lang="ts">
import { computed, ref, watch } from 'vue'
import { ApiError, api } from './api'

// Picks a folder inside the server's configured mounts, as `mount/folder/...`. The path can
// also be typed; the list shows the sub-folders of whatever is selected.
const props = defineProps<{ libraryId: string }>()
const path = defineModel<string>({ required: true })
const emit = defineEmits<{ error: [error: unknown] }>()

const folders = ref<string[]>([])
const truncated = ref(false)
const missing = ref(false)

const crumbs = computed(() => {
  const parts = path.value.split('/').filter(Boolean)
  return parts.map((name, i) => ({ name, path: parts.slice(0, i + 1).join('/') }))
})

async function load() {
  try {
    const res = await api<{ folders: string[]; truncated: boolean }>(
      'GET',
      `/folders?library_id=${props.libraryId}&path=${encodeURIComponent(path.value.replace(/^\/+|\/+$/g, ''))}`,
    )
    folders.value = res.folders
    truncated.value = res.truncated
    missing.value = false
  } catch (e) {
    folders.value = []
    missing.value = true
    if (!(e instanceof ApiError && e.status === 404)) emit('error', e)
  }
}

const open = (sub: string) => (path.value = path.value ? `${path.value.replace(/\/+$/, '')}/${sub}` : sub)
watch(path, load, { immediate: true })
</script>

<template>
  <div class="picker">
    <label>Folder <input v-model.lazy="path" placeholder="mount/folder" required /></label>
    <nav aria-label="Folder path">
      <button type="button" @click="path = ''">All mounts</button>
      <template v-for="c in crumbs" :key="c.path">
        / <button type="button" @click="path = c.path">{{ c.name }}</button>
      </template>
    </nav>
    <p v-if="missing"><small class="error">This folder does not exist on the server.</small></p>
    <ul v-else-if="folders.length" class="folders">
      <li v-for="f in folders" :key="f">
        <button type="button" @click="open(f)">📁 {{ f }}</button>
      </li>
    </ul>
    <p v-else><small>No sub-folders.</small></p>
    <p v-if="truncated"><small>Only the first 500 folders are shown; type the path to go deeper.</small></p>
  </div>
</template>

<style scoped>
.picker nav {
  display: flex;
  flex-wrap: wrap;
  gap: 0.25rem;
  align-items: center;
}
.folders {
  list-style: none;
  padding: 0;
  max-height: 14rem;
  overflow-y: auto;
  border: 1px solid color-mix(in srgb, currentColor 25%, transparent);
}
.folders button {
  width: 100%;
  text-align: left;
  border: 0;
  background: none;
  padding: 0.25rem 0.5rem;
  cursor: pointer;
}
.folders button:hover {
  background: color-mix(in srgb, currentColor 10%, transparent);
}
</style>
