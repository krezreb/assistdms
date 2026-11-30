// Platform adapter (SPEC.md §11.7). Features ask for capabilities instead of sniffing the
// user agent. Web and PWA have no native file access; the desktop adapter arrives with Tauri (M7).

export interface PlatformCapabilities {
  nativeOpen: boolean
  revealOriginal: boolean
  discoverRoots: boolean
  copyLocalPath: boolean
  installablePwa: boolean
}

export interface NativeDocumentRef {
  documentId: string
  revisionId: string
  locationId: string
}

export interface PlatformAdapter {
  kind: 'web' | 'pwa' | 'desktop'
  capabilities: PlatformCapabilities
  openOriginal(ref: NativeDocumentRef): Promise<void>
  revealOriginal(ref: NativeDocumentRef): Promise<void>
  copyLocalPath(ref: NativeDocumentRef): Promise<void>
}

const unsupported = () =>
  Promise.reject(new Error('Not available in the browser. Use the preview or download instead.'))

export const platform: PlatformAdapter = {
  kind: matchMedia('(display-mode: standalone)').matches ? 'pwa' : 'web',
  // installablePwa turns on with the web manifest and service worker (M2).
  capabilities: {
    nativeOpen: false,
    revealOriginal: false,
    discoverRoots: false,
    copyLocalPath: false,
    installablePwa: false,
  },
  openOriginal: unsupported,
  revealOriginal: unsupported,
  copyLocalPath: unsupported,
}
