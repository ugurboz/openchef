// The landing page's behaviour: the hero lines appear once, blocks rise into place once,
// the quota board answers, the install tabs switch and copy, the language menu closes on
// Escape. Everything is readable without it (the `.js` class gates every hidden state).
import { pickCook, type Cook, type Importance } from '../lib/route.ts';

type Live = Record<
  'vPick' | 'whyRoom' | 'whyReserve' | 'plusReview' | 'vWait' | `mod_${Importance}`,
  string
>;

const reduced = () => matchMedia('(prefers-reduced-motion: reduce)').matches;

function typeHero(): void {
  const lines = document.querySelectorAll<HTMLElement>('#hero-log .line');
  lines.forEach((line, i) => {
    if (reduced()) line.classList.add('on');
    else setTimeout(() => line.classList.add('on'), 300 + i * 420);
  });
}

function reveal(): void {
  const blocks = document.querySelectorAll<HTMLElement>('.rv');
  if (reduced() || !('IntersectionObserver' in window)) {
    blocks.forEach((b) => b.classList.add('in'));
    return;
  }
  const io = new IntersectionObserver(
    (entries) => {
      for (const e of entries) {
        if (!e.isIntersecting) continue;
        e.target.classList.add('in');
        io.unobserve(e.target);
      }
    },
    { threshold: 0, rootMargin: '0px 0px -8% 0px' },
  );
  blocks.forEach((b) => io.observe(b));
}

function quotaBoard(live: Live): void {
  const rows = [...document.querySelectorAll<HTMLElement>('.brow')];
  const verdict = document.getElementById('verdict');
  if (!rows.length || !verdict) return;
  const importance = () =>
    (document.querySelector<HTMLInputElement>('#imp input:checked')?.value ?? 'routine') as Importance;
  const render = () => {
    const used = {} as Record<Cook, number>;
    for (const r of rows) {
      const k = r.dataset.k as Cook;
      const n = Number(r.querySelector('input')!.value);
      used[k] = n;
      r.querySelector<HTMLElement>('.fill')!.style.width = `${n}%`;
      r.querySelector('output')!.textContent = `${n} %`;
    }
    const { who, reserveHit } = pickCook(used);
    for (const r of rows) {
      const k = r.dataset.k as Cook;
      r.classList.toggle('pick', k === who);
      r.classList.toggle('out', (k === 'claude' ? 80 : 100) - used[k] <= 0);
    }
    if (!who) {
      verdict.innerHTML = live.vWait;
      return;
    }
    const why = (who !== 'claude' && reserveHit ? live.whyReserve : live.whyRoom).replace('{who}', who);
    const imp = importance();
    verdict.innerHTML =
      live.vPick.replace('{who}', who).replace('{model}', live[`mod_${imp}`]).replace('{why}', why) +
      (imp === 'critical' ? ` ${live.plusReview}` : '');
  };
  rows.forEach((r) => r.querySelector('input')!.addEventListener('input', render));
  document.querySelectorAll('#imp input').forEach((i) => i.addEventListener('change', render));
  render();
}

function installTabs(): void {
  const cmd = document.getElementById('cmd');
  const panel = document.getElementById('install-cmd');
  const tabs = [...document.querySelectorAll<HTMLButtonElement>('[role="tab"]')];
  const select = (tab: HTMLButtonElement) => {
    for (const t of tabs) {
      const on = t === tab;
      t.setAttribute('aria-selected', String(on));
      t.tabIndex = on ? 0 : -1;
    }
    if (cmd) cmd.textContent = tab.dataset.cmd ?? '';
    panel?.setAttribute('aria-labelledby', tab.id);
  };
  tabs.forEach((tab, i) => {
    tab.addEventListener('click', () => select(tab));
    tab.addEventListener('keydown', (e) => {
      const step = e.key === 'ArrowRight' ? 1 : e.key === 'ArrowLeft' ? -1 : 0;
      if (!step) return;
      const next = tabs[(i + step + tabs.length) % tabs.length];
      select(next);
      next.focus();
    });
  });
  const copy = document.getElementById('copy');
  copy?.addEventListener('click', async () => {
    const label = copy.textContent;
    try {
      await navigator.clipboard.writeText(cmd?.textContent ?? '');
      copy.textContent = copy.dataset.copied ?? label;
    } catch {
      // Clipboard refused (insecure context or permission): select the text instead.
      const range = document.createRange();
      if (cmd) range.selectNodeContents(cmd);
      getSelection()?.removeAllRanges();
      getSelection()?.addRange(range);
    }
    setTimeout(() => (copy.textContent = label), 1400);
  });
}

function languageMenu(): void {
  const menu = document.querySelector<HTMLDetailsElement>('.lang');
  if (!menu) return;
  menu.addEventListener('keydown', (e) => {
    if (e.key !== 'Escape' || !menu.open) return;
    menu.open = false;
    menu.querySelector('summary')?.focus();
  });
  document.addEventListener('click', (e) => {
    if (menu.open && !menu.contains(e.target as Node)) menu.open = false;
  });
}

export function start(): void {
  const raw = document.getElementById('oc-live')?.textContent ?? '{}';
  typeHero();
  reveal();
  quotaBoard(JSON.parse(raw) as Live);
  installTabs();
  languageMenu();
}
