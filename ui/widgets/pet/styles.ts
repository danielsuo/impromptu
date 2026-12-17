/** DOM style element ID for Swarm Companion styles. */
export const PET_STYLE_ID = 'imp-pet-styles';

const PET_CSS = `@layer widgets {
  .imp-pet-pill {
    display: inline-flex; align-items: center; gap: 6px; min-height: 24px;
    padding: 2px 8px 2px 5px; border-radius: var(--imp-radius-pill, 999px);
    border: 1px solid var(--bd); background: var(--soft); color: var(--fg);
    font: inherit; font-size: var(--imp-fs-xs, 12px); font-weight: 500; line-height: 1.2;
    cursor: pointer; flex: 0 0 auto; max-width: 240px;
  }
  .imp-pet-pill[hidden], .imp-pet-popover[hidden] { display: none; }
  @media (hover: hover) {
    .imp-pet-pill:hover { border-color: var(--accent); background: color-mix(in oklch, var(--accent) 8%, var(--soft)); }
    .imp-pet-focus-row:hover { border-color: var(--accent); background: var(--soft); }
  }
  .imp-pet-pill[data-pet-mood="attention"] { border-color: color-mix(in oklch, var(--warn) 65%, var(--bd)); }
  .imp-pet-pill[data-pet-mood="attention"][data-pet-severity="bad"] { border-color: color-mix(in oklch, var(--bad) 58%, var(--bd)); }
  .imp-pet-pill[data-pet-mood="attention"][data-pet-severity="bad"] .imp-pet-label { color: var(--bad); }
  .imp-pet-pill[data-pet-mood="attention"][data-pet-severity="warn"] .imp-pet-label { color: var(--warn); }
  .imp-pet-pill[data-pet-mood="working"] { border-color: color-mix(in oklch, var(--ok) 58%, var(--bd)); }
  .imp-pet-pill[data-pet-mood="sleeping"] { color: var(--muted); }
  .imp-pet-label { overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .imp-pet-count {
    display: inline-flex; align-items: center; justify-content: center; min-width: 18px;
    padding: 0 5px; border-radius: var(--imp-radius-pill, 999px); font-size: var(--imp-fs-xs, 12px); font-weight: 700;
    background: var(--surface); border: 1px solid var(--bd); color: var(--fg);
    font-variant-numeric: tabular-nums;
  }
  .imp-pet-pill[data-pet-mood="attention"] .imp-pet-count { color: var(--bad); border-color: color-mix(in oklch, var(--bad) 55%, var(--bd)); }
  .imp-pet-pill[data-pet-mood="attention"][data-pet-severity="warn"] .imp-pet-count { color: var(--warn); border-color: color-mix(in oklch, var(--warn) 65%, var(--bd)); }
  .imp-pet-pill[data-pet-mood="working"] .imp-pet-count { color: var(--ok); border-color: color-mix(in oklch, var(--ok) 55%, var(--bd)); }
  @media (min-width: 1101px) {
    .imp-pet-pill[data-pet-mood="attention"] .imp-pet-count { display: none; }
  }
  .imp-pet-avatar { display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto; }
  .imp-pet-svg { display: block; overflow: visible; }
  .imp-pet-svg .pet-body { fill: color-mix(in oklch, var(--accent) 16%, var(--surface)); stroke: var(--accent); stroke-width: 1.8; }
  .imp-pet-svg .pet-ear { fill: color-mix(in oklch, var(--accent) 26%, var(--surface)); stroke: var(--accent); stroke-width: 1.6; stroke-linejoin: round; }
  .imp-pet-svg .pet-eye { fill: var(--fg); }
  .imp-pet-svg .pet-eye-sleep { fill: none; stroke: var(--muted); stroke-width: 1.8; stroke-linecap: round; }
  .imp-pet-svg .pet-spark { fill: var(--ok); }
  .imp-pet-svg[data-pet-mood="attention"] .pet-body,
  .imp-pet-svg[data-pet-mood="attention"] .pet-ear { stroke: var(--warn); fill: color-mix(in oklch, var(--warn) 18%, var(--surface)); }
  .imp-pet-svg[data-pet-mood="attention"] .pet-spark { fill: var(--bad); }
  .imp-pet-svg[data-pet-mood="attention"][data-pet-severity="warn"] .pet-spark { fill: var(--warn); }
  .imp-pet-svg[data-pet-mood="working"] .pet-body,
  .imp-pet-svg[data-pet-mood="working"] .pet-ear { stroke: var(--ok); fill: color-mix(in oklch, var(--ok) 15%, var(--surface)); }
  .imp-pet-svg[data-pet-mood="sleeping"] .pet-body,
  .imp-pet-svg[data-pet-mood="sleeping"] .pet-ear { stroke: var(--muted); fill: var(--soft); }
  .imp-pet-svg[data-pet-mood="sleeping"] .pet-spark { fill: var(--muted); }
  .imp-pet-popover {
    position: fixed; right: 12px; top: 50px; z-index: calc(var(--imp-z-popover, 50) + 5);
    width: min(336px, calc(100vw - 24px)); max-height: min(460px, calc(100dvh - 88px));
    display: flex; flex-direction: column; background: var(--imp-surface-base, var(--surface));
    border: 1px solid var(--imp-outline, var(--bd)); border-radius: var(--imp-radius-lg, 10px);
    box-shadow: var(--shadow-float); overflow: hidden; overscroll-behavior: contain;
    opacity: 1; transform: translate3d(0, 0, 0);
    transition: opacity var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)),
      transform var(--imp-dur-fast, 150ms) var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1));
  }
  @starting-style {
    .imp-pet-popover:not([hidden]) { opacity: 0; transform: translate3d(0, -8px, 0); }
  }
  .imp-pet-card { display: flex; flex-direction: column; gap: 10px; padding: 12px; overflow: auto; overscroll-behavior: contain; }
  .imp-pet-hdr { display: flex; align-items: center; gap: 10px; }
  .imp-pet-stage-btn {
    width: 52px; height: 52px; min-height: 52px; padding: 0; cursor: pointer;
    border-radius: var(--imp-radius-md, 8px); border: 1px solid var(--bd); background: var(--soft);
    display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto;
  }
  .imp-pet-hdr-meta { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 2px; }
  .imp-pet-title-row { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; }
  .imp-pet-title { font-size: var(--imp-fs-sm, 0.8125rem); font-weight: 700; color: var(--fg); margin: 0; }
  .imp-pet-mood-tag {
    font-size: var(--imp-fs-xs, 12px); font-weight: 600; padding: 1px 6px; text-transform: capitalize;
    border-radius: var(--imp-radius-pill, 999px); border: 1px solid var(--bd); background: var(--soft); color: var(--muted);
  }
  .imp-pet-mood-tag[data-pet-mood="working"] { color: var(--ok); border-color: color-mix(in oklch, var(--ok) 55%, var(--bd)); }
  .imp-pet-mood-tag[data-pet-mood="attention"] { color: var(--bad); border-color: color-mix(in oklch, var(--bad) 55%, var(--bd)); }
  .imp-pet-mood-tag[data-pet-mood="attention"][data-pet-severity="warn"] { color: var(--warn); border-color: color-mix(in oklch, var(--warn) 65%, var(--bd)); }
  .imp-pet-mood-tag[data-pet-mood="calm"] { color: var(--accent); border-color: color-mix(in oklch, var(--accent) 55%, var(--bd)); }
  .imp-pet-sub { font-size: var(--imp-fs-xs, 12px); color: var(--muted); line-height: 1.35; }
  .imp-pet-close { width: 28px; height: 28px; min-height: 28px; padding: 0; display: inline-flex; align-items: center; justify-content: center; flex: 0 0 auto; }
  .imp-pet-kpi-group { display: flex; flex-direction: column; gap: 4px; }
  .imp-pet-section-lbl { font-size: var(--imp-fs-xs, 12px); font-weight: 600; color: var(--muted); line-height: 1.2; }
  .imp-pet-kpis { display: grid; grid-template-columns: repeat(4, minmax(0, 1fr)); gap: 6px; }
  .imp-pet-kpi { display: flex; flex-direction: column; gap: 2px; padding: 6px 8px; border-radius: var(--imp-radius-sm, 6px); border: 1px solid var(--bd); background: var(--soft); }
  .imp-pet-kpi-val { font-size: var(--imp-fs-md, 1rem); font-weight: 700; line-height: 1.15; color: var(--fg); font-variant-numeric: tabular-nums; }
  .imp-pet-kpi-val.is-ok { color: var(--ok); }
  .imp-pet-kpi-val.is-warn { color: var(--warn); }
  .imp-pet-kpi-val.is-accent { color: var(--accent); }
  .imp-pet-kpi-val.is-muted { color: var(--muted); }
  .imp-pet-kpi-lbl { font-size: var(--imp-fs-xs, 12px); color: var(--muted); }
  .imp-pet-tasks-bar {
    font-size: var(--imp-fs-xs, 12px); color: var(--muted); display: flex; align-items: center; justify-content: space-between;
    gap: 8px; padding: 4px 8px; border-radius: var(--imp-radius-sm, 6px);
    background: color-mix(in oklch, var(--soft) 72%, var(--surface)); border: 1px solid var(--bd);
  }
  .imp-pet-focus-list { display: flex; flex-direction: column; gap: 4px; }
  .imp-pet-focus-row {
    display: flex; align-items: center; gap: 8px; width: 100%; padding: 6px 8px;
    border-radius: var(--imp-radius-sm, 6px); border: 1px solid var(--bd); background: var(--surface);
    text-align: left; cursor: pointer;
  }
  .imp-pet-focus-main { flex: 1; min-width: 0; display: flex; flex-direction: column; gap: 1px; }
  .imp-pet-focus-id { font-size: var(--imp-fs-xs, 12px); font-weight: 600; color: var(--fg); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .imp-pet-focus-detail { font-size: var(--imp-fs-xs, 12px); color: var(--muted); overflow: hidden; text-overflow: ellipsis; white-space: nowrap; }
  .imp-pet-actions { display: flex; align-items: center; gap: 6px; flex-wrap: wrap; padding-top: 4px; border-top: 1px solid var(--bd); }
  .imp-pet-actions button { font-size: var(--imp-fs-xs, 12px); min-height: 28px; padding: 4px 9px; }
  @keyframes imp-pet-bob { 0%, 100% { transform: translate3d(0, 0, 0); } 50% { transform: translate3d(0, -1.5px, 0); } }
  @keyframes imp-pet-blink { 0%, 92%, 100% { transform: scaleY(1); } 96% { transform: scaleY(0.15); } }
  @keyframes imp-pet-hop { 0% { transform: translate3d(0, 0, 0) scale(1); } 40% { transform: translate3d(0, -4px, 0) scale(1.06); } 100% { transform: translate3d(0, 0, 0) scale(1); } }
  @media (prefers-reduced-motion: no-preference) {
    .imp-pet-svg[data-pet-mood="working"]:not([data-pet-quiet="1"]) .pet-creature { animation: imp-pet-bob 2.2s ease-in-out infinite; transform-origin: center; }
    .imp-pet-svg:not([data-pet-mood="sleeping"]):not([data-pet-quiet="1"]) .pet-eyes { animation: imp-pet-blink 5.2s ease-in-out infinite; transform-origin: 18px 19px; }
    .imp-pet-svg.is-pat .pet-creature { animation: imp-pet-hop 280ms var(--imp-ease-out, cubic-bezier(0.23, 1, 0.32, 1)) 1; transform-origin: center; }
  }
  @media (max-width: 1100px) {
    .imp-pet-label { display: none; }
    .imp-pet-pill { padding: 2px 6px 2px 4px; gap: 4px; }
  }
  @media (max-width: 768px), (pointer: coarse) {
    .imp-pet-pill { position: relative; min-height: 30px; height: 30px; min-width: 44px; }
    .imp-pet-pill::after { content: ''; position: absolute; inset: -7px -2px; }
    .imp-pet-close { width: 44px; height: 44px; min-height: 44px; }
    .imp-pet-actions button { min-height: 44px; }
  }
  @media (max-width: 640px) {
    .imp-pet-kpis { grid-template-columns: repeat(2, minmax(0, 1fr)); }
  }
}`;

/** Injects Swarm Companion styles once into the document head. */
export function ensurePetStyles(): void {
  if (typeof document === 'undefined' || document.getElementById(PET_STYLE_ID)) return;
  const style = document.createElement('style');
  style.id = PET_STYLE_ID;
  style.textContent = PET_CSS;
  (document.head || document.documentElement)?.appendChild(style);
}
