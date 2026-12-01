import { createApp } from 'vue'
import App from './App.vue'
import { platform } from './platform'

createApp(App).mount('#app')

// The desktop app bundles its own assets and must not register a service worker (SPEC.md §11.2).
if (import.meta.env.PROD && platform.capabilities.installablePwa) {
  navigator.serviceWorker.register('/sw.js').catch((e) => console.warn('service worker not registered', e))
}
