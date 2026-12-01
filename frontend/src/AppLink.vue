<script setup lang="ts">
import { navigate } from './router'

const props = defineProps<{ to: string }>()

function click(e: MouseEvent) {
  if (e.button !== 0 || e.ctrlKey || e.metaKey || e.shiftKey || e.altKey) return
  e.preventDefault()
  navigate(props.to)
}
</script>

<template>
  <a :href="to" @click="click"><slot /></a>
</template>
