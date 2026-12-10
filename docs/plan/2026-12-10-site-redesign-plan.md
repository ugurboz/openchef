# Website redesign — implementation plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development (recommended) or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** Replace the OpenChef landing page and docs theme with the approved saffron design, in English, Turkish, Simplified Chinese and Spanish.

**Architecture:** One `Landing.astro` built from small section components reads its words from a per-language JSON file; `src/pages/index.astro` renders English and `src/pages/[lang]/index.astro` the other three. The two pieces of logic (who cooks next, which install methods show) live in plain TypeScript modules with `node:test` tests; one small client script wires the page's controls. Starlight gets the same tokens and four locales.

**Tech Stack:** Astro 7.4.12, Starlight 0.43.1, TypeScript (strict), `@fontsource-variable/inter`, Node 26 `node:test` with native type stripping, pnpm 9.

**Spec:** [`2026-12-10-site-redesign.md`](2026-12-10-site-redesign.md); copy and layout: [`2026-12-10-site-draft.html`](2026-12-10-site-draft.html) (its `T.en` and `T.tr` objects are the English and Turkish strings).

## Global Constraints

- Palette exactly: `--ground #0f0e0c`, `--surface #1a1814`, `--surface-2 #24211c`, `--surface-3 #2e2a23`, `--ink #f4f1ea`, `--ink-2 #d9d4c9`, `--muted #8a857b`, `--accent #f2b33d`, `--accent-ink #16130c`; docs light-mode accent `#a8740f`.
- One typeface, Inter (self-hosted); monospace only inside elements with `data-ui`.
- The logo is the tree from `docs/assets/openchef.svg` with `#d97757` → `#f2b33d` and `#8d877d` → `#8a857b`.
- "sandbox" is never translated; the Turkish text never says "kum havuzu".
- No provider logos, no star counts, no quotes, no team names, no "help translate" call.
- No request to another origin on page load (no Google Fonts, no analytics).
- Hosting is **Vercel** at the domain root (D-086): `base: '/'`; every internal link still goes through `import.meta.env.BASE_URL` so a future base change is one line; `trailingSlash: 'always'`.
- Until v0.1 ships, nothing public may promise a release: the landing page shows only "from source" (`RELEASED = false`) and the docs' Install and Quickstart pages open with a note that the first release is coming.
- Commits follow Conventional Commits and carry **no** `Co-Authored-By: Claude` or "Generated with" lines (repo rule).
- Never stage `.superpowers/`, `.taste-skill/` or `site/.taste-skill/`.

## Review Focus

1. **Spanish and Chinese at 390px:** longer Spanish lines must not overflow; the hero lead and each promise must stay within budget → length test in Task 2, inspector at 390px in Task 7.
2. **No JavaScript:** every block must be visible when the script never runs (the reveal must not hide content by default) → build-output test in Task 4.
3. **Keyboard only:** the language menu closes on Escape and returns focus; quota bars and importance control work with arrows → manual key steps in Task 5.
4. **Base path:** a hard-coded root link would break the day the base changes → build-output test in Task 4 checks every internal link is built from `BASE_URL`.
5. **Before release:** with `RELEASED = false` no Homebrew or installer command may appear → test in Task 3.

---

### Task 1: Foundations — branch, tokens, font, logo, docs theme, locales

**Files:**
- Modify: `.gitignore` (add `.superpowers/`, `.taste-skill/`)
- Create: `site/src/styles/tokens.css` (tokens §8, Inter import, base `body`, focus ring)
- Modify: `site/src/styles/custom.css` (map tokens onto `--sl-color-*`, dark and light)
- Modify: `site/src/assets/logo.svg`, `site/public/favicon.svg` (the tree logo, saffron)
- Modify: `site/astro.config.mjs` (`site: 'https://openchef.vercel.app'` until the real Vercel URL is known, `base: '/'`, `customCss: ['./src/styles/tokens.css', './src/styles/custom.css']`, `defaultLocale: 'root'`, `locales: { root: { label: 'English', lang: 'en' }, tr: { label: 'Türkçe' }, 'zh-cn': { label: '简体中文', lang: 'zh-CN' }, es: { label: 'Español' } }`)
- Modify: `site/package.json` (add `@fontsource-variable/inter`, script `"test": "node --test tests/"`)
- Delete: `.github/workflows/site.yml` (GitHub Pages deploy; Vercel replaces it)
- Modify: `docs/decisions/log.md` (D-086: the site is hosted on Vercel at the domain root and goes public before v0.1, with no release promised; supersedes the Pages part of D-043 and the timing in D-083)
- Modify: `site/src/content/docs/start/install.md`, `site/src/content/docs/start/quickstart.md` (a `:::note` at the top: not released yet, build from source until v0.1)

**Interfaces:**
- Produces: CSS custom properties named in Global Constraints, available on every page.

- [ ] **Step 1:** `git switch infra/dist-site && git fetch && git merge origin/main`; resolve conflicts keeping `main`'s Rust and docs and the branch's `site/`. Expected: clean merge commit.
- [ ] **Step 2:** `cd site && pnpm add @fontsource-variable/inter` and write the files above.
- [ ] **Step 3:** `pnpm build`. Expected: "Complete!", the links validator reports no errors, `dist/tr/` does not exist yet (no Turkish docs) and English pages build.
- [ ] **Step 4:** `pnpm preview --port 4329` and open `/openchef/start/install/` in dark and light mode: saffron accent, tree logo in the header and the tab icon.
- [ ] **Step 5: Commit** `git add .gitignore site/src/styles site/src/assets/logo.svg site/public/favicon.svg site/astro.config.mjs site/package.json site/pnpm-lock.yaml && git commit -m "feat(site): saffron tokens, Inter, the tree logo and four locales"`

### Task 2: Strings — English and Turkish, with the checks that guard every language

**Files:**
- Create: `site/src/i18n/en.json`, `site/src/i18n/tr.json` (every key of the draft's `T.en`/`T.tr`, minus `draft`; plus `metaTitle`, `metaDescription`)
- Create: `site/src/i18n/index.ts`
- Test: `site/tests/i18n.test.ts`

**Interfaces:**
- Produces: `export type Lang = 'en' | 'tr' | 'zh-cn' | 'es'`; `export const LANGS: readonly { lang: Lang; label: string; path: string }[]` (`path` is `''` for English, `'tr/'` etc.); `export type Strings = typeof en`; `export function strings(lang: Lang): Strings`; `export const READY: readonly Lang[]` (languages whose file exists; `['en', 'tr']` after this task).

- [ ] **Step 1: Write the failing tests** in `site/tests/i18n.test.ts`:
  - `every ready language has exactly the English keys`: for each `READY` lang, `Object.keys(strings(lang)).sort()` deep-equals English's.
  - `no string is empty`: every value `.trim().length > 0`.
  - `sandbox is never translated`: for each key whose English value contains "sandbox", the other language's value contains "sandbox"; `strings('tr')` serialised does not match `/kum havuz/i`.
  - `the first screen fits`: for every ready lang, `lead.length <= 190` and each of `p1`…`p4` `<= 130`.
- [ ] **Step 2:** `cd site && node --test tests/` → FAIL (module not found).
- [ ] **Step 3:** Write the JSON files from the draft and `index.ts` (static JSON imports; `strings` throws for a language not in `READY`).
- [ ] **Step 4:** `node --test tests/` → all pass.
- [ ] **Step 5: Commit** `git commit -m "feat(site): landing strings in English and Turkish, with language checks"` (stage `site/src/i18n site/tests`).

### Task 3: Logic — who cooks next, and which install methods show

**Files:**
- Create: `site/src/site.ts`, `site/src/lib/route.ts`, `site/src/lib/install.ts`
- Test: `site/tests/route.test.ts`, `site/tests/install.test.ts`

**Interfaces:**
- Produces:
  - `site.ts`: `export const RELEASED = false;`
  - `route.ts`: `export type Cook = 'claude' | 'codex' | 'antigravity'`; `export type Importance = 'routine' | 'important' | 'critical'`; `export function pickCook(used: Record<Cook, number>, reserve = 20): { who: Cook | null; reserveHit: boolean }` — room is `100 - used` (Claude: `100 - reserve - used`); the cook with the most room above 0 wins, ties in the order claude, codex, antigravity; `who` is `null` when none has room; `reserveHit` is `used.claude >= 100 - reserve`.
  - `install.ts`: `export type Method = { id: 'brew' | 'script' | 'powershell' | 'source'; label: string; command: string }`; `export function installMethods(released: boolean): Method[]` — released: all four in that order; not released: only `source`. Commands exactly as spec §9.

- [ ] **Step 1: Write the failing tests:**
  - `pickCook({claude:93,codex:31,antigravity:18})` → `{who:'antigravity', reserveHit:true}`
  - `pickCook({claude:40,codex:31,antigravity:18})` → `{who:'antigravity', reserveHit:false}`
  - `pickCook({claude:10,codex:50,antigravity:50})` → `{who:'claude', reserveHit:false}` (room 70 vs 50)
  - `pickCook({claude:80,codex:100,antigravity:100})` → `{who:null, reserveHit:true}`
  - `pickCook({claude:0,codex:20,antigravity:20})` → `{who:'claude'}` (80 vs 80 tie: claude first)
  - `installMethods(false).map(m=>m.id)` deep-equals `['source']`, and no command contains `brew` or `installer`.
  - `installMethods(true).map(m=>m.id)` deep-equals `['brew','script','powershell','source']`; every command starts with the spec's text.
- [ ] **Step 2:** `node --test tests/` → FAIL.
- [ ] **Step 3:** Implement the three modules.
- [ ] **Step 4:** `node --test tests/` → pass.
- [ ] **Step 5: Commit** `git commit -m "feat(site): routing demo and install methods as tested modules"`.

### Task 4: The English landing page

**Files:**
- Replace: `site/src/pages/index.astro` (renders `<Landing lang="en" />`)
- Create: `site/src/components/landing/Landing.astro` (head, `lang`, `hreflang` alternates for `READY`, sections in spec order), and one component per section: `Nav.astro`, `Hero.astro`, `HeroTerminal.astro`, `What.astro`, `Ways.astro`, `Never.astro`, `QuotaBoard.astro`, `Away.astro`, `DecisionLog.astro`, `Checked.astro`, `Safe.astro`, `Install.astro`, `Involved.astro`, `Footer.astro`
- Create: `site/src/styles/landing.css`
- Create: `site/src/scripts/landing.ts` (typing once, reveal once, quota board via `pickCook`, importance radios, install tabs via `installMethods(RELEASED)`, copy button, language menu)
- Test: `site/tests/build.test.ts`

**Interfaces:**
- Consumes: `strings`, `LANGS`, `READY` (Task 2); `pickCook`, `installMethods`, `RELEASED` (Task 3).
- Produces: `Landing.astro` prop `lang: Lang`.

- [ ] **Step 1: Write the failing test** `site/tests/build.test.ts` (runs after `pnpm build`, reads `dist/index.html`):
  - `internal links come from the base`: every `href`/`src` starting with `/` starts with the configured base (read `base` from `astro.config.mjs`), and the language links are `${base}`, `${base}tr/`, …
  - `content shows without script`: the stylesheet hides `.rv` only under `.js .rv` (the script adds `js` to `<html>`); `dist/index.html` contains the `h1` "Yes, Chef." and all ten section headings from `strings('en')`.
  - `no third-party request`: no `https://fonts.googleapis.com` and no `<script src="http`.
  - `install before release`: the page does not contain `brew install` while `RELEASED` is false.
- [ ] **Step 2:** `pnpm build && node --test tests/` → FAIL.
- [ ] **Step 3:** Build the components from the draft's markup and CSS, words from `strings(lang)`, links through `import.meta.env.BASE_URL`; the hero terminal and decision log carry `data-ui`; the footer wordmark fits its container.
- [ ] **Step 4:** `pnpm build && node --test tests/` → pass.
- [ ] **Step 5: Commit** `git commit -m "feat(site): the new landing page in English"`.

### Task 5: Gate the English page

**Files:** whatever the findings touch in `site/src/components/landing/` and `site/src/styles/landing.css`.

- [ ] **Step 1:** `pnpm build && pnpm preview --port 4329`; run `node ~/.claude/skills/taste-skill/scripts/inspect.mjs http://localhost:4329/openchef/ --out ../.taste-skill/build-en`. Expected: 0 FAIL except the recorded exceptions (monospace inside `data-ui`, the hatched reserve). Five type sizes or fewer.
- [ ] **Step 2:** Read every screenshot. At 1440×900 all four promises are visible without scrolling; nothing overlaps or is cut at 390px.
- [ ] **Step 3:** ui-ux-pro-max checks, one query each (`python3 -I ~/.claude/skills/ui-ux-pro-max/scripts/search.py "<q>" --domain ux`): "language menu escape focus", "radio group arrow keys", "range input label value", "copy button feedback", "video autoplay controls"; plus `--stack astro`. Fix what they flag.
- [ ] **Step 4:** Keyboard only: Tab reaches every control in visual order; Escape closes the language menu and focus returns to its button; arrows move the quota bars and the importance radios; Enter/Space copies.
- [ ] **Step 5:** Repeat 1–4 until clean, at most three rounds; then `git commit -m "fix(site): landing page passes the design and UX gate"`.

### Task 6: Turkish

**Files:**
- Create: `site/src/pages/[lang]/index.astro` (`getStaticPaths` from `READY` minus `en`)
- Create: `site/src/content/docs/tr/start/install.md`, `site/src/content/docs/tr/start/quickstart.md`

- [ ] **Step 1:** Extend `build.test.ts`: `dist/tr/index.html` exists, has `lang="tr"`, and its `h1` and section headings equal `strings('tr')`.
- [ ] **Step 2:** `pnpm build && node --test tests/` → FAIL.
- [ ] **Step 3:** Add the route and the two docs pages (meaning, not word-for-word; commands unchanged; "sandbox" kept).
- [ ] **Step 4:** `pnpm build && node --test tests/` → pass; inspector at 390px on `/openchef/tr/` → no overflow.
- [ ] **Step 5: Commit** `git commit -m "feat(site): Turkish landing page, install and quickstart"`.

### Task 7: Chinese and Spanish (agy), checked by the lead

**Files:**
- Create: `site/src/i18n/zh-cn.json`, `site/src/i18n/es.json`; `site/src/content/docs/{zh-cn,es}/start/{install,quickstart}.md`
- Modify: `site/src/i18n/index.ts` (`READY` gains `zh-cn`, `es`)

- [ ] **Step 1:** Brief for agy (one run per language): translate `en.json` and the two docs pages by meaning for developers; keep keys, commands, code, product names and the word "sandbox" unchanged; keep each `p1`–`p4` under 130 characters and `lead` under 190.
- [ ] **Step 2:** `node --test tests/` with the new `READY` → the i18n checks pass (keys, empties, sandbox, lengths).
- [ ] **Step 3:** Lead reads both files against English; fix meaning errors.
- [ ] **Step 4:** `pnpm build && node --test tests/`; inspector at 390px on `/openchef/zh-cn/` and `/openchef/es/` → no overflow, Chinese renders in a CJK face.
- [ ] **Step 5: Commit** `git commit -m "feat(site): Chinese and Spanish landing pages, install and quickstart"`.

### Task 8: README in step with the site (separate PR to `main`)

**Files:** `README.md`, `README.tr.md`, `docs/assets/openchef.svg` (saffron tree)

- [ ] **Step 1:** Branch `lead/readme-refresh` from `main`.
- [ ] **Step 2:** Apply findings R1–R7 from the lead audit: Chef-first workflow (no `pipeline`/`run`), away instead of unattended, the four promises and "not another coding agent; no API key or subscription" near the top, `ctrl+s` and `/away` in the quick start, roadmap ticks, the logo and badges in saffron.
- [ ] **Step 3:** Open the PR; docs-only CI passes in about a minute; auto-merge.

---

### Task 9: Publish on Vercel

**Files:** `site/vercel.json` only if the build needs settings Vercel does not detect (framework Astro, root `site/`, pnpm).

- [ ] **Step 1:** `cd site && npx vercel@latest login` (the maintainer approves the login link once).
- [ ] **Step 2:** `npx vercel@latest link --yes --project openchef` from `site/`; root directory `site`, framework Astro.
- [ ] **Step 3:** `npx vercel@latest deploy --prod`. Expected: a production URL.
- [ ] **Step 4:** Set `site` in `astro.config.mjs` to that URL, rebuild, redeploy; open `/`, `/tr/`, `/zh-cn/`, `/es/`, `/start/install/` on the live URL and run the inspector once on it.
- [ ] **Step 5: Commit** `git commit -m "feat(site): publish on Vercel (D-086)"`; tell the maintainer the URL.

**Later, outside this plan:** new screenshots and footage after #421 and #422 (spec §12); the remaining docs translations; the launch checklist with #62 (spec §15.9, now: `RELEASED = true`, the tap and secret, the repository's Website field, Vercel's Git integration for previews if wanted); the TUI accent decision.
