# ADR-005: Svelte 5 + SvelteKit static SPA admin, embedded in the binary

- **Status:** Proposed
- **Date:** 2026-12-07
- **Deciders:** TODO

## Context

Ochna needs an administration interface for editors and administrators: managing
schemas, content, users and permissions, and later publishing and an AI-assisted panel.
Because the product ships as a single binary (ADR-004) that should be easy to install,
the admin must not require a separate Node.js runtime or separate hosting in production.
The admin is a client of the same public APIs as any other consumer.

## Decision

1. The admin is written with **Svelte 5** and **SvelteKit**, built as a **static
   single-page application** (static adapter, client-side rendering only; no Node server
   at runtime). It lives in `admin/` and uses pnpm.
2. The build output (`admin/build`) is **embedded in the Rust binary** and served by it,
   so the all-in-one deployment is one artifact. The container image also carries the
   static files (see infra/Dockerfile). The exact embedding mechanism is TODO.
3. The admin talks to the server only through its public APIs; it has no privileged
   back door. This keeps the permission model (ADR-003) uniform.
4. Dependencies are managed and the build is checked in CI (install, check, lint, test,
   build).

## Consequences

- No Node.js runtime is needed to run Ochna; operations stay simple.
- The Rust build now depends on the admin build having run (when embedding at compile
  time), so build order matters locally and in CI and Docker. TODO: provide a
  development fallback so Rust-only contributors can build without Node.
- A static SPA has no server-side rendering, which is acceptable for an authenticated
  admin tool; it is not suitable for public, SEO-sensitive pages (the public site is
  not the admin's job).
- Svelte 5 is a relatively young major version with a smaller ecosystem than the
  largest frameworks; fewer ready-made components. Accepted trade-off for size and
  simplicity.
- The binary grows by the size of the admin assets, and an admin change requires
  rebuilding the binary. Release process must produce them together.
- Versioning: the admin and server ship together, so API compatibility between them is
  controlled by the release, not negotiated at runtime.

## Alternatives considered

- **React (or another mainstream framework) SPA.** Larger ecosystem and hiring pool; but
  larger bundles and more boilerplate. Not chosen, though it would also be viable.
- **Server-rendered admin in Rust (for example templates plus htmx).** No JavaScript
  build in the main build, but a complex editing experience (schema builder, rich
  editors, an agent panel) is harder to build and maintain this way.
- **SvelteKit with a Node server (SSR).** More capabilities, but reintroduces a Node
  runtime and a second deployable. Rejected for the default deployment.
- **Separately hosted admin.** Flexible, but weakens the one-binary story and adds
  CORS/versioning concerns. May be supported for advanced users later, since the
  admin only uses public APIs.
