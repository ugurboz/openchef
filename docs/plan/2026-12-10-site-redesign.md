# Website redesign — design

*2026-12-10 · lead, with the maintainer · status: **approved** (the maintainer approved the
draft in the browser and said to start building)*
*Branch: `infra/dist-site` (#62). Approved draft: [`2026-12-10-site-draft.html`](2026-12-10-site-draft.html).*

## 1. Intent

The current landing page is hard to follow and reads as Claude's brand. The new site must
make OpenChef's real purpose obvious and trustworthy:

- OpenChef is **not another coding agent**. It asks for **no API key, account or new
  subscription**. It runs the Claude Code, Codex and Antigravity the user **already
  installed**, with their own logins.
- It makes those subscriptions work **better than the user could by hand**: every token
  well spent, no stalls when one runs out, and the work goes on **while the user is away**,
  until the job is done.

The kitchen metaphor stays as the way the page teaches the model (head chef, cooks, shifts,
order ticket, tasting, a second cook, served).

## 2. Goals

1. The first screen says what it is and its four promises:
   - **It works until the job is done**: approve the plan at night; in the morning the
     project is built, tested and merged.
   - **Every token is well spent**: Chef spends the user's limits better than they could by
     hand (the strongest model for hard steps, the cheapest for easy ones).
   - **It never stops**: when one subscription runs out, the next carries on.
   - **Only checked work lands**: every step is tested and reviewed by another provider.
2. Each promise has its own section with proof: a real run, a live routing demo, an example
   night, Chef's decision log.
3. Trust: local only, open source, tests on three OSes, a link to the written limits.
4. Install that is correct the day the site goes live (Homebrew, script, PowerShell,
   source).
5. Support means **contribution, not money**: star, feedback and bug reports, help
   requests and ideas (Discussions), pull requests, good first issues.
6. English, Turkish, Simplified Chinese, Spanish.

## 3. Non-goals

Sponsorship (later, room left in "Get involved"), a custom domain (D-043), translating the
generated CLI reference, a blog or analytics, team names on the landing page, asking
visitors to help translate.

## 4. Anti-goals

Looking like a provider's brand or showing their logos; jokes, emoji or cartoons; more
than one live element; invented proof (users, quotes, star counts); commands that do not
work yet; third-party requests on page load; claiming behaviour OpenChef does not have
(for example, that Chef notices by itself that the user left: the user tells it).

## 5. Constraints

Astro 7.4 + Starlight 0.43, GitHub Pages at `/openchef` (D-043), relative links, links
validator; the site goes public with v0.1 (D-083); `ugurboz/homebrew-tap` and
`HOMEBREW_TAP_TOKEN` are created before the first tag; CJK needs system fallback fonts;
the TUI fragments stay English in every language.

## 6. Approaches considered

1. Product-led, calm, dark (**chosen**). 2. Light editorial. 3. Tidy the current page.

## 7. Decided

| Topic | Decision |
|---|---|
| Palette | Saffron `#f2b33d` on warm near-black `#0f0e0c` (§8) |
| Type | Inter, self-hosted; system monospace only inside `data-ui` fragments |
| Words | "sandbox" is never translated ("kum havuzu" is wrong); translations follow meaning, not words |
| Proof | No star counts, logos or quotes; "1,000+ tests" rounded down; the example night is labelled as an example |
| Positioning | "Not another coding agent; no API key, account or new subscription" appears in the first screen's facts and in "What OpenChef is" |
| Presence | Chef knows the user is away because the user says so (or `/away`); at the desk risky requests go to the user, away the task moves into the sandbox and keeps building (D-079, D-085) |
| Support | Contribution routes only; no names; no translation call |
| Design skills | taste-skill (house rules, inspector) and ui-ux-pro-max (UX and accessibility checks, Astro notes, pre-delivery checklist) |

## 8. Visual system

Tokens: `--ground #0f0e0c`, `--surface #1a1814`, `--surface-2 #24211c`, `--surface-3
#2e2a23`, `--ink #f4f1ea`, `--ink-2 #d9d4c9`, `--muted #8a857b`, `--accent #f2b33d`,
`--accent-ink #16130c`. Fully round buttons, square media, no shadows at rest except the
hero terminal, no gradients except the hatched reserve zone inside the quota board (a TUI
pattern). Five type sizes at most in the build (the draft has more; tighten). Docs: same
tokens, Starlight light mode keeps the accent darkened to `#a8740f`.

## 9. The page (copy: the approved draft's EN and TR strings)

1. **First screen**: "Yes, Chef." · lead "Approve the plan and go to sleep. OpenChef runs
   the Claude Code, Codex and Antigravity you already have as one team, from one screen,
   until the work is done." · Install, Star on GitHub · the four promises · facts line
   "Free and open source · No API keys, no new subscription · macOS, Linux and Windows" ·
   the HTML terminal of a real run, Chef's lines typing in once. All four promises must be
   visible without scrolling at 1440×900.
2. **What OpenChef is**: the positioning paragraph and the kitchen legend table.
3. **Your cooks, your way**: one screen, Chef at the head; three ways: one after another
   (everyday), side by side (big plans), checking each other (important work); note on
   `ctrl+t`, `/mode`, importance, "be careful".
4. **It never stops, it never wastes**: the handover text; "Chef spends your limits better
   than you could by hand" (importance picks the model, frugal by default, most room left,
   20 % reserve); switching by hand vs. with OpenChef; **the quota board** (the live
   element): three draggable bars (claude with the hatched 20 % reserve, codex, antigravity),
   importance segmented control, the chosen row highlighted with "cooks next", a verdict
   line, a note that it is simplified.
5. **It works until the job is done**: Chef stands in for you (four points), the example
   night (23:10 → 07:20, labelled as an example), at your desk vs. away, Chef's decision
   log (`/decisions`).
6. **Only checked work lands**: the real run of 7 December with its seven timed steps (the
   review that found a real bug highlighted), a screenshot and the recorded video.
7. **Safe by design**: local only, your branch is safe, sandbox when you want one,
   permissions you already know, Apache-2.0, 1,000+ tests; link to the security notes.
8. **Install**: tabs (Homebrew, macOS/Linux script, Windows PowerShell, from source), copy
   button, then `openchef init` and `openchef`; `RELEASED` switch (§ below).
9. **Built in the open**: star, how to contribute; feedback or bug report, help or ideas
   (Discussions), pull request, good first issue.
10. **Footer**: Start / Learn / Talk / Language columns, the not-affiliated line, the
    wordmark with the mark, fitting the width.

Install commands: `brew install ugurboz/tap/openchef`; the cargo-dist shell and PowerShell
installers from `releases/latest/download/`; `cargo install --git
https://github.com/ugurboz/openchef --locked openchef`. `RELEASED` in `site/src/site.ts`:
false shows only "from source" with a note that the first release is coming.

## 10. Motion

The hero lines type in once; the quota board answers drags and the importance control;
blocks rise 16px into place once as they enter. Hover and focus on every control.
`prefers-reduced-motion` shows everything in place.

## 11. Languages

Starlight `locales`: root English, `tr`, `zh-cn`, `es`. Landing page strings in
`site/src/i18n/{en,tr,zh-cn,es}.json`, one `Landing` component, `[lang]` route for the
three; a missing key fails the build; `hreflang`, `lang`, no automatic redirect. English
and Turkish by the lead; Chinese and Spanish by agy, checked by the lead (same keys,
commands untouched, "sandbox" untranslated, fits at 390px). At launch: landing page,
Install and Quickstart in all four; other docs after, with Starlight's English fallback.
No "help translate" call.

## 12. Pictures

Hero and decision log: HTML fragments of real output (`data-ui`). Section 6: the current
screenshot and video until new ones are recorded after #421 and #422 with all three
providers showing quota data and the Antigravity pool named `antigravity`. The TUI's own
accent (xterm 173) is a separate decision for the maintainer and Elif.

## 13. Accessibility and performance

WCAG AA, visible focus, keyboard for every control (the quota bars are native range
inputs with labels, the importance control is a radio group), alt text, `lang`, no layout
shift, no third-party requests, small deferred script, video loads its poster only.

## 14. Quality gate

`pnpm build` with the links validator; the taste-skill inspector at 1440/768/390 with 0
FAIL on the English page (allowed exceptions recorded: monospace inside `data-ui`, the
hatched reserve pattern), the translated pages at 390px; ui-ux-pro-max outcome checks for
the language menu, install tabs, copy button, quota board, video, plus its Astro notes and
pre-delivery checklist; screenshots read and critiqued, at most three fix rounds.

## 15. Delivery

1. Merge `main` into `infra/dist-site`.
2. Foundations: tokens, Inter, Starlight theme, `locales`, string files, language menu,
   `RELEASED`.
3. English landing page, sections 1–10; gate.
4. Turkish landing page; Install and Quickstart in Turkish.
5. Chinese and Spanish by agy; checked; gate at 390px.
6. README (EN and TR) to match (separate PR to `main`).
7. New pictures after #421 and #422.
8. After launch: remaining docs translations.
9. Launch checklist with #62 (tap, secret, `RELEASED = true`, Pages, Website field, social
   preview in the new palette).
