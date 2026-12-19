/**
 * Key-indexed 1D Fenwick (Binary Indexed Tree) fixed & variable-size virtualizer (`ui/SPEC.md` §1.1, §5.1, §7.2.3).
 * Sustains 100k+ items with O(n) build, O(log n) point resize, O(log n) prefix offset, single-pass
 * O(log n) binary-lifting offset search, anchor-stable dynamic measurement, and pinned focused/editing rows.
 */

export type VirtualKey = string | number;

export type ScrollAlign = 'start' | 'center' | 'end' | 'nearest';

export interface VirtualItem {
  readonly index: number;
  readonly key: VirtualKey;
  /** Offset in px from scroll start. */
  readonly start: number;
  /** Current item size in px (measured or estimated). */
  readonly size: number;
  /** `start + size`. */
  readonly end: number;
  /** `true` when this item matches `pinnedKey` (retained mounted even outside the overscan window). */
  readonly pinned: boolean;
}

export interface VirtualRange {
  /** Inclusive start index of the contiguous `[startIndex, endIndex)` overscan window. */
  readonly startIndex: number;
  /** Exclusive end index of the contiguous `[startIndex, endIndex)` overscan window. */
  readonly endIndex: number;
  /** Exact total extent (px) across all items. */
  readonly totalSize: number;
  /** Leading spacer size (px) before `startIndex`. */
  readonly offsetBefore: number;
  /** Trailing spacer size (px) after `endIndex`. */
  readonly offsetAfter: number;
  /** Ordered items to mount (`[startIndex, endIndex)` plus off-screen `pinnedKey` if active). */
  readonly items: readonly VirtualItem[];
}

export interface VirtualizerOptions {
  readonly count: number;
  /** Default item extent in px (`> 0`). */
  readonly estimateSize: number;
  /** Stable key resolver; defaults to identity index `(i) => i`. */
  readonly keyFor?: (index: number) => VirtualKey;
  /** Extra items mounted before and after the visible window; default `4`. */
  readonly overscan?: number;
  /** Active/focused/editing key retained in `range().items` even when scrolled out of view. */
  readonly pinnedKey?: VirtualKey | null;
  readonly signal?: AbortSignal;
}

export interface VirtualAttachOptions {
  readonly axis?: 'y' | 'x';
  readonly onChange: (range: VirtualRange) => void;
  readonly signal: AbortSignal;
}

export interface Virtualizer {
  readonly count: number;
  readonly totalSize: number;
  readonly scrollOffset: number;
  readonly viewportSize: number;
  readonly pinnedKey: VirtualKey | null;
  range(): VirtualRange;
  setViewport(scrollOffset: number, viewportSize: number): void;
  /** Updates item size at `index` in O(log n); returns scroll adjustment (px) keeping visible anchor stationary. */
  measureIndex(index: number, size: number): number;
  /** Updates item size for `key` in O(log n); returns scroll adjustment (px) keeping visible anchor stationary. */
  measureKey(key: VirtualKey, size: number): number;
  setPinnedKey(key: VirtualKey | null): void;
  setItems(next: {
    readonly count: number;
    readonly keyFor?: (index: number) => VirtualKey;
    readonly estimateSize?: number;
  }): void;
  indexOfKey(key: VirtualKey): number;
  offsetOf(index: number): number;
  sizeOf(index: number): number;
  indexAtOffset(offset: number): number;
  scrollToIndex(index: number, opts?: { readonly align?: ScrollAlign }): number;
  scrollToKey(key: VirtualKey, opts?: { readonly align?: ScrollAlign }): number | null;
  attach(scroller: HTMLElement, opts: VirtualAttachOptions): () => void;
}

const DEFAULT_OVERSCAN = 4;

const EMPTY_RANGE: VirtualRange = Object.freeze({
  startIndex: 0,
  endIndex: 0,
  totalSize: 0,
  offsetBefore: 0,
  offsetAfter: 0,
  items: Object.freeze([]),
});

function highestPowerOfTwo(n: number): number {
  if (n <= 0) return 0;
  return 1 << (31 - Math.clz32(n));
}

function sanitizeCount(count: number): number {
  if (!Number.isFinite(count) || count <= 0) return 0;
  return Math.floor(count);
}

function sanitizeEstimate(size: number): number {
  if (!Number.isFinite(size) || size <= 0) return 1;
  return size;
}

export function createVirtualizer(opts: VirtualizerOptions): Virtualizer {
  let count = sanitizeCount(opts.count);
  let estimate = sanitizeEstimate(opts.estimateSize);
  let customKeyFor: ((index: number) => VirtualKey) | null = opts.keyFor ?? null;
  const overscan = Math.max(0, Math.floor(opts.overscan ?? DEFAULT_OVERSCAN));
  let pinnedKey: VirtualKey | null = opts.pinnedKey ?? null;

  let scrollOffset = 0;
  let viewportSize = 0;
  let total = 0;
  let highBit = 0;
  let sizes = new Float64Array(0);
  let bit = new Float64Array(1); // 1-indexed Fenwick tree of length `count + 1`
  let uniform = true;

  // Measured extents keyed by item key so insertions/reorders keep prior measurements.
  const measuredByKey = new Map<VirtualKey, number>();
  let keyIndexCache: Map<VirtualKey, number> | null = null;

  // Optional bound DOM scroller sync.
  let boundScroller: {
    readonly el: HTMLElement;
    readonly axis: 'y' | 'x';
    readonly notify: () => void;
    setScroll(next: number): void;
  } | null = null;
  let detachBound: (() => void) | null = null;

  const keyAt = (index: number): VirtualKey => (customKeyFor !== null ? customKeyFor(index) : index);

  const rebuildTree = (preserveMeasured: boolean): void => {
    keyIndexCache = null;
    highBit = highestPowerOfTwo(count);

    if (count === 0) {
      sizes = new Float64Array(0);
      bit = new Float64Array(1);
      total = 0;
      uniform = true;
      if (!preserveMeasured) measuredByKey.clear();
      return;
    }

    if (!preserveMeasured || measuredByKey.size === 0) {
      // O(1) uniform fast path; allocates Fenwick buffers lazily only on first non-uniform measurement.
      sizes = new Float64Array(0);
      bit = new Float64Array(1);
      total = count * estimate;
      uniform = true;
      return;
    }

    const nextSizes = new Float64Array(count);
    const nextBit = new Float64Array(count + 1);
    const retained = new Map<VirtualKey, number>();
    let sum = 0;
    let hasCustom = false;

    for (let i = 0; i < count; i++) {
      const k = keyAt(i);
      const measured = measuredByKey.get(k);
      let s = estimate;
      if (measured !== undefined) {
        retained.set(k, measured);
        s = measured;
        if (s !== estimate) hasCustom = true;
      }
      nextSizes[i] = s;
      sum += s;
      const idx1 = i + 1;
      const acc = nextBit[idx1]! + s;
      nextBit[idx1] = acc;
      const parent = idx1 + (idx1 & -idx1);
      if (parent <= count) {
        nextBit[parent] = nextBit[parent]! + acc;
      }
    }

    measuredByKey.clear();
    for (const [k, v] of retained) measuredByKey.set(k, v);

    if (!hasCustom) {
      sizes = new Float64Array(0);
      bit = new Float64Array(1);
      total = count * estimate;
      uniform = true;
      return;
    }

    sizes = nextSizes;
    bit = nextBit;
    total = sum;
    uniform = false;
  };

  /** Materializes the Fenwick tree in linear O(n) time upon the first variable-height measurement. */
  const materializeFenwick = (): void => {
    if (!uniform || count === 0) return;
    const nextSizes = new Float64Array(count);
    nextSizes.fill(estimate);
    const nextBit = new Float64Array(count + 1);
    for (let i = 1; i <= count; i++) {
      const acc = nextBit[i]! + estimate;
      nextBit[i] = acc;
      const parent = i + (i & -i);
      if (parent <= count) {
        nextBit[parent] = nextBit[parent]! + acc;
      }
    }
    sizes = nextSizes;
    bit = nextBit;
    highBit = highestPowerOfTwo(count);
    uniform = false;
  };

  /** Prefix sum over `[0, endExclusive)` in O(1) (uniform) or O(log n) (Fenwick). */
  const offsetOf = (index: number): number => {
    if (count === 0 || Number.isNaN(index) || index <= 0) return 0;
    const clamped = index >= count ? count : Math.floor(index);
    if (clamped === count) return total;
    if (uniform) return clamped * estimate;
    let sum = 0;
    for (let i = clamped; i > 0; i -= i & -i) {
      sum += bit[i]!;
    }
    return sum;
  };

  const sizeOf = (index: number): number => {
    if (!Number.isFinite(index) || index < 0 || index >= count) return 0;
    const i = Math.floor(index);
    return uniform ? estimate : sizes[i]!;
  };

  /** Largest index in `[0, count - 1]` with `offsetOf(index) <= offset` via O(log n) binary lifting. */
  const indexAtOffset = (offset: number): number => {
    if (count === 0) return -1;
    if (!Number.isFinite(offset) || offset <= 0) return 0;
    if (offset >= total) return count - 1;
    if (uniform) {
      return Math.min(count - 1, Math.floor(offset / estimate));
    }
    let pos = 0;
    let acc = 0;
    for (let step = highBit; step > 0; step >>= 1) {
      const next = pos + step;
      if (next <= count && acc + bit[next]! <= offset) {
        pos = next;
        acc += bit[next]!;
      }
    }
    return pos >= count ? count - 1 : pos;
  };

  const indexOfKey = (key: VirtualKey): number => {
    if (count === 0) return -1;
    if (customKeyFor === null) {
      return typeof key === 'number' && Number.isInteger(key) && key >= 0 && key < count ? key : -1;
    }
    if (keyIndexCache === null) {
      const map = new Map<VirtualKey, number>();
      for (let i = 0; i < count; i++) {
        const k = customKeyFor(i);
        if (!map.has(k)) map.set(k, i);
      }
      keyIndexCache = map;
    }
    return keyIndexCache.get(key) ?? -1;
  };

  const measureIndex = (index: number, rawSize: number): number => {
    if (!Number.isFinite(index) || index < 0 || index >= count || !Number.isFinite(rawSize)) return 0;
    const i = Math.floor(index);
    const nextSize = Math.max(0, rawSize);
    const prevSize = uniform ? estimate : sizes[i]!;
    const key = keyAt(i);
    measuredByKey.set(key, nextSize);

    const delta = nextSize - prevSize;
    if (delta === 0) return 0;

    // Anchor check before mutation: only items strictly above the top visible anchor shift scrollOffset.
    const anchorIndex = scrollOffset > 0 ? indexAtOffset(scrollOffset) : 0;
    const adjustScroll = scrollOffset > 0 && i < anchorIndex;

    materializeFenwick();
    sizes[i] = nextSize;
    total = Math.max(0, total + delta);
    for (let b = i + 1; b <= count; b += b & -b) {
      bit[b] = bit[b]! + delta;
    }

    if (!adjustScroll) return 0;

    const prevScroll = scrollOffset;
    scrollOffset = Math.max(0, scrollOffset + delta);
    const appliedDelta = scrollOffset - prevScroll;
    if (appliedDelta !== 0 && boundScroller !== null) {
      // Update spacer via onChange before setting scrollTop when growing so near-bottom resize is never clamped.
      if (appliedDelta > 0) {
        boundScroller.notify();
        boundScroller.setScroll(scrollOffset);
      } else {
        boundScroller.setScroll(scrollOffset);
        boundScroller.notify();
      }
    }
    return appliedDelta === 0 ? 0 : appliedDelta;
  };

  const measureKey = (key: VirtualKey, size: number): number => {
    const idx = indexOfKey(key);
    if (idx === -1) return 0;
    return measureIndex(idx, size);
  };

  const setViewport = (nextOffset: number, nextViewportSize: number): void => {
    if (Number.isFinite(nextOffset)) {
      scrollOffset = Math.max(0, nextOffset);
    }
    if (Number.isFinite(nextViewportSize)) {
      viewportSize = Math.max(0, nextViewportSize);
    }
  };

  const setPinnedKey = (key: VirtualKey | null): void => {
    if (pinnedKey === key) return;
    pinnedKey = key;
    boundScroller?.notify();
  };

  const setItems = (next: {
    readonly count: number;
    readonly keyFor?: (index: number) => VirtualKey;
    readonly estimateSize?: number;
  }): void => {
    count = sanitizeCount(next.count);
    if (next.keyFor !== undefined) {
      customKeyFor = next.keyFor;
    }
    if (next.estimateSize !== undefined) {
      estimate = sanitizeEstimate(next.estimateSize);
    }
    rebuildTree(true);
    const maxScroll = Math.max(0, total - viewportSize);
    if (scrollOffset > maxScroll) {
      scrollOffset = maxScroll;
      boundScroller?.setScroll(scrollOffset);
    }
    boundScroller?.notify();
  };

  const makeItem = (index: number, start: number, size: number, pinned: boolean): VirtualItem => ({
    index,
    key: keyAt(index),
    start,
    size,
    end: start + size,
    pinned,
  });

  const range = (): VirtualRange => {
    if (count === 0) return EMPTY_RANGE;

    const clampedScroll = Math.max(0, Math.min(scrollOffset, Math.max(0, total - viewportSize)));
    const firstVisible = indexAtOffset(clampedScroll);
    const endEdge = clampedScroll + viewportSize;
    // Pixel `endEdge` is exclusive when `viewportSize > 0` so an item starting exactly at `endEdge` is outside.
    const probeEnd = endEdge - Math.max(1e-7, endEdge * Number.EPSILON * 2);
    const lastVisible =
      viewportSize > 0 ? (probeEnd <= 0 ? 0 : indexAtOffset(probeEnd)) : firstVisible;

    const startIndex = Math.max(0, firstVisible - overscan);
    const endIndex = Math.min(count, Math.max(firstVisible, lastVisible) + 1 + overscan);

    const pinnedIndex = pinnedKey !== null ? indexOfKey(pinnedKey) : -1;
    const pinBefore = pinnedIndex >= 0 && pinnedIndex < startIndex;
    const pinAfter = pinnedIndex >= 0 && pinnedIndex >= endIndex;

    const offsetBefore = offsetOf(startIndex);
    const windowLen = endIndex - startIndex;
    const items = new Array<VirtualItem>(windowLen + (pinBefore || pinAfter ? 1 : 0));

    let writeIdx = 0;
    if (pinBefore) {
      items[writeIdx++] = makeItem(pinnedIndex, offsetOf(pinnedIndex), sizeOf(pinnedIndex), true);
    }

    let cursor = offsetBefore;
    for (let i = startIndex; i < endIndex; i++) {
      const sz = uniform ? estimate : sizes[i]!;
      items[writeIdx++] = makeItem(i, cursor, sz, i === pinnedIndex);
      cursor += sz;
    }

    if (pinAfter) {
      items[writeIdx++] = makeItem(pinnedIndex, offsetOf(pinnedIndex), sizeOf(pinnedIndex), true);
    }

    const offsetAfter = Math.max(0, total - cursor);

    return {
      startIndex,
      endIndex,
      totalSize: total,
      offsetBefore,
      offsetAfter,
      items,
    };
  };

  const scrollToIndex = (index: number, scrollOpts?: { readonly align?: ScrollAlign }): number => {
    if (count === 0 || !Number.isFinite(index)) return scrollOffset;
    const clamped = Math.max(0, Math.min(count - 1, Math.floor(index)));
    const align = scrollOpts?.align ?? 'nearest';
    const start = offsetOf(clamped);
    const size = sizeOf(clamped);
    const end = start + size;
    const maxScroll = Math.max(0, total - viewportSize);

    let target: number;
    switch (align) {
      case 'start':
        target = start;
        break;
      case 'end':
        target = end - viewportSize;
        break;
      case 'center':
        target = start - (viewportSize - size) * 0.5;
        break;
      case 'nearest':
        if (start < scrollOffset) {
          target = start;
        } else if (end > scrollOffset + viewportSize) {
          target = size >= viewportSize ? start : end - viewportSize;
        } else {
          target = scrollOffset;
        }
        break;
    }

    const resolved = Math.max(0, Math.min(maxScroll, target));
    scrollOffset = resolved;
    if (boundScroller !== null) {
      boundScroller.setScroll(resolved);
      boundScroller.notify();
    }
    return resolved;
  };

  const scrollToKey = (key: VirtualKey, scrollOpts?: { readonly align?: ScrollAlign }): number | null => {
    const idx = indexOfKey(key);
    if (idx === -1) return null;
    return scrollToIndex(idx, scrollOpts);
  };

  const attach = (scroller: HTMLElement, attachOpts: VirtualAttachOptions): (() => void) => {
    detachBound?.();
    if (attachOpts.signal.aborted || opts.signal?.aborted) {
      return () => {};
    }

    const axis = attachOpts.axis ?? 'y';
    const ctrl = new AbortController();
    let expectedScroll: number | null = null;

    const currentScroll = (): number => (axis === 'x' ? Math.abs(scroller.scrollLeft) : scroller.scrollTop);
    const readScroller = (): void => {
      setViewport(currentScroll(), axis === 'x' ? scroller.clientWidth : scroller.clientHeight);
    };

    const notify = (): void => {
      if (ctrl.signal.aborted) return;
      attachOpts.onChange(range());
    };

    const setScroll = (next: number): void => {
      expectedScroll = next;
      if (axis === 'x') {
        const rtl = scroller.ownerDocument.defaultView?.getComputedStyle(scroller).direction === 'rtl';
        scroller.scrollLeft = rtl ? -next : next;
      } else {
        scroller.scrollTop = next;
      }
    };

    let observer: ResizeObserver | null = null;
    if (typeof ResizeObserver === 'function') {
      observer = new ResizeObserver(() => {
        if (ctrl.signal.aborted) return;
        readScroller();
        notify();
      });
      observer.observe(scroller);
    }

    scroller.addEventListener(
      'scroll',
      () => {
        if (ctrl.signal.aborted) return;
        if (expectedScroll !== null) {
          const target = expectedScroll;
          expectedScroll = null;
          if (Math.abs(currentScroll() - target) < 1) return;
        }
        readScroller();
        notify();
      },
      { passive: true, signal: ctrl.signal },
    );

    const binding = { el: scroller, axis, notify, setScroll };
    boundScroller = binding;

    const detach = (): void => {
      if (ctrl.signal.aborted) return;
      ctrl.abort();
      if (observer !== null) {
        observer.disconnect();
        observer = null;
      }
      if (boundScroller === binding) {
        boundScroller = null;
      }
      if (detachBound === detach) {
        detachBound = null;
      }
    };

    detachBound = detach;
    attachOpts.signal.addEventListener('abort', detach, { once: true, signal: ctrl.signal });

    readScroller();
    notify();
    return detach;
  };

  rebuildTree(false);

  if (opts.signal && !opts.signal.aborted) {
    opts.signal.addEventListener(
      'abort',
      () => {
        detachBound?.();
        measuredByKey.clear();
        keyIndexCache = null;
      },
      { once: true },
    );
  }

  return {
    get count(): number {
      return count;
    },
    get totalSize(): number {
      return total;
    },
    get scrollOffset(): number {
      return scrollOffset;
    },
    get viewportSize(): number {
      return viewportSize;
    },
    get pinnedKey(): VirtualKey | null {
      return pinnedKey;
    },
    range,
    setViewport,
    measureIndex,
    measureKey,
    setPinnedKey,
    setItems,
    indexOfKey,
    offsetOf,
    sizeOf,
    indexAtOffset,
    scrollToIndex,
    scrollToKey,
    attach,
  };
}
