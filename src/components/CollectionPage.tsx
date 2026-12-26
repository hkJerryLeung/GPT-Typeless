import { useLayoutEffect, useRef, useState } from "react";

// A shortcut finishing a recording would navigate home and discard the draft.
// Automatic installation must wait for the same editing and I/O window.
export function useCollectionActivity(active: boolean, onChange: (value: boolean) => void) {
  useLayoutEffect(() => {
    if (!active) return;
    onChange(true);
    return () => onChange(false);
  }, [active, onChange]);
}

// The full result set stays searchable. Only the current slice mounts controls.
export function useCollectionPage<T>(items: readonly T[], size: number) {
  const [requested, setRequested] = useState(0);
  const nav = useRef<HTMLElement>(null);
  const last = Math.max(0, Math.ceil(items.length / size) - 1);
  const page = Math.min(requested, last);
  const start = page * size;
  const end = Math.min(start + size, items.length);
  const go = (target: number) => {
    setRequested(target);
    nav.current?.closest(".app-content")?.scrollTo({ top: 0 });
  };
  const pages = [0, page - 1, page, page + 1, last]
    .filter((n, i, all) => n >= 0 && n <= last && all.indexOf(n) === i);
  return {
    rows: items.slice(start, end),
    resetPage: () => setRequested(0),
    controls: last > 0 && <nav className="collection-pages" ref={nav} aria-label="分頁">
      <span role="status">{start + 1}–{end} / {items.length}</span>
      <button type="button" disabled={!page} onClick={() => go(page - 1)}>上一頁</button>
      {pages.map((n, i) => <span key={n}>
        {i > 0 && n - pages[i - 1] > 1 && <span aria-hidden="true">…</span>}
        <button type="button" aria-label={`第 ${n + 1} 頁`} aria-current={n === page ? "page" : undefined}
          onClick={() => go(n)}>{n + 1}</button>
      </span>)}
      <button type="button" disabled={page === last} onClick={() => go(page + 1)}>下一頁</button>
    </nav>,
  };
}
