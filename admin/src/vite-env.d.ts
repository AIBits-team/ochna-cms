/// <reference types="vite/client" />

interface ImportMetaEnv {
  readonly VITE_OCHNA_URL?: string;
  readonly VITE_OCHNA_MOCK?: string;
}

interface ImportMeta {
  readonly env: ImportMetaEnv;
}
