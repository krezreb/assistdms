// Service worker (SPEC.md §11.2). Caches only the public app shell: index.html, the hashed
// /assets/ files it references, the manifest and icons. API responses, documents, previews and
// anything private are never cached; offline, the shell shows a disconnected state.
const CACHE = 'shell-v1'
const STATIC = ['/manifest.webmanifest', '/icons/icon-192.png', '/icons/icon-512.png']

async function cacheShell() {
  const cache = await caches.open(CACHE)
  const res = await fetch('/', { cache: 'no-store' })
  if (!res.ok) return
  const html = await res.clone().text()
  const assets = [...new Set([...html.matchAll(/\/assets\/[\w.-]+/g)].map((m) => m[0]))]
  await cache.put('/', res)
  const missing = []
  for (const path of [...STATIC, ...assets]) if (!(await cache.match(path))) missing.push(path)
  await cache.addAll(missing)
  for (const req of await cache.keys()) {
    const path = new URL(req.url).pathname
    if (path.startsWith('/assets/') && !assets.includes(path)) await cache.delete(req)
  }
}

self.addEventListener('install', (event) => event.waitUntil(cacheShell().then(() => self.skipWaiting())))
self.addEventListener('activate', (event) => event.waitUntil(self.clients.claim()))

self.addEventListener('fetch', (event) => {
  const url = new URL(event.request.url)
  if (event.request.method !== 'GET' || url.origin !== location.origin || url.pathname.startsWith('/api/')) return
  if (event.request.mode === 'navigate') {
    // Network first so a new build is picked up; the cached shell only when the server is unreachable.
    event.respondWith(
      fetch(event.request)
        .then((res) => {
          event.waitUntil(cacheShell().catch(() => {}))
          return res
        })
        .catch(() => caches.match('/')),
    )
  } else if (url.pathname.startsWith('/assets/') || STATIC.includes(url.pathname)) {
    event.respondWith(caches.match(event.request).then((hit) => hit || fetch(event.request)))
  }
})
