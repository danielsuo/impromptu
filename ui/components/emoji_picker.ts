import {cmpMakeEl} from './composer_helpers';
import {
  CMP_EMOJI_CATEGORIES,
  cmpEmojiEntryByChar,
  cmpGetRecentEmojis,
  cmpRecordRecentEmoji,
  cmpSearchEmojis,
  type EmojiCatalogEntry,
} from './emoji_data';
import {animateDismiss} from './motion';

/**
 * Render the filtered or categorized emoji grid inside the popover body.
 * @param {!HTMLElement} gridBody Grid body container.
 * @param {!HTMLElement} tabsBar Category tabs container.
 * @param {string} query Search query string.
 * @param {string} activeCat Active category identifier.
 */
function cmpRenderEmojiGrid(
  gridBody: HTMLElement,
  tabsBar: HTMLElement,
  query: string,
  activeCat: string,
): void {
  const mkEmojiBtn = (
    ch: string,
    entry?: EmojiCatalogEntry,
  ): HTMLButtonElement => {
    const title = entry ? `:${entry.shortcode}: — ${entry.name}` : ch;
    return cmpMakeEl(
      'button',
      {
        type: 'button',
        class: 'imp-cmp-emoji-btn',
        'data-emoji': ch,
        ...(entry ? {'data-shortcode': entry.shortcode} : {}),
        title,
        'aria-label': entry?.name || ch,
      },
      ch,
    );
  };

  const frag = document.createDocumentFragment();
  const q = query.trim();
  Array.from(
    tabsBar.querySelectorAll<HTMLButtonElement>('[data-emoji-cat]'),
  ).forEach((tab) => {
    const isActive = !q && tab.dataset.emojiCat === activeCat;
    tab.classList.toggle('active', isActive);
    tab.setAttribute('aria-selected', isActive ? 'true' : 'false');
  });

  if (q) {
    const hits = cmpSearchEmojis(q);
    if (!hits.length) {
      gridBody.replaceChildren(
        cmpMakeEl(
          'div',
          {class: 'imp-cmp-emoji-empty'},
          `No emoji matching "${q}"`,
        ),
      );
      return;
    }
    const sec = cmpMakeEl('div', {class: 'imp-cmp-emoji-section'});
    sec.appendChild(
      cmpMakeEl(
        'div',
        {class: 'imp-cmp-emoji-sec-hdr'},
        `Results (${hits.length})`,
      ),
    );
    const grid = cmpMakeEl('div', {class: 'imp-cmp-emoji-grid'});
    for (const entry of hits) grid.appendChild(mkEmojiBtn(entry.emoji, entry));
    sec.appendChild(grid);
    frag.appendChild(sec);
    gridBody.replaceChildren(frag);
    return;
  }

  if (activeCat === 'recent') {
    const recentChars = cmpGetRecentEmojis();
    if (recentChars.length) {
      const recSec = cmpMakeEl('div', {
        class: 'imp-cmp-emoji-section',
        'data-cmp-emoji-recent': '1',
      });
      recSec.appendChild(
        cmpMakeEl('div', {class: 'imp-cmp-emoji-sec-hdr'}, 'Frequently Used'),
      );
      const recGrid = cmpMakeEl('div', {class: 'imp-cmp-emoji-grid'});
      for (const ch of recentChars)
        recGrid.appendChild(mkEmojiBtn(ch, cmpEmojiEntryByChar(ch)));
      recSec.appendChild(recGrid);
      frag.appendChild(recSec);
    }
  }

  const catsToShow =
    activeCat === 'recent'
      ? CMP_EMOJI_CATEGORIES.filter((c) => c.id !== 'recent')
      : CMP_EMOJI_CATEGORIES.filter((c) => c.id === activeCat);

  for (const cat of catsToShow) {
    const items = cmpSearchEmojis('', cat.id);
    if (!items.length) continue;
    const sec = cmpMakeEl('div', {
      class: 'imp-cmp-emoji-section',
      'data-emoji-section': cat.id,
    });
    sec.appendChild(
      cmpMakeEl('div', {class: 'imp-cmp-emoji-sec-hdr'}, cat.label),
    );
    const grid = cmpMakeEl('div', {class: 'imp-cmp-emoji-grid'});
    const seen = new Set<string>();
    for (const entry of items) {
      if (seen.has(entry.emoji)) continue;
      seen.add(entry.emoji);
      grid.appendChild(mkEmojiBtn(entry.emoji, entry));
    }
    sec.appendChild(grid);
    frag.appendChild(sec);
  }
  gridBody.replaceChildren(frag);
}

/**
 * Dismiss a composer popover with exit animation when motion is available.
 * @param {!HTMLElement} pop Popover container element.
 */
export function cmpDismissPopover(pop: HTMLElement): void {
  if (pop.classList.contains('hidden')) return;
  if (pop.isConnected) {
    void animateDismiss(
      pop,
      'pop',
      () => {
        pop.classList.add('hidden');
      },
      {direction: 'up'},
    );
  } else {
    pop.classList.add('hidden');
  }
}

/**
 * Build the searchable emoji picker popover with category tabs, Recent row, and keyboard navigation.
 * @param {function(string): void} onSelect Callback invoked with the chosen emoji character.
 * @param {function(): void} onEscape Callback invoked when Escape closes the popover.
 * @return {!Object} Popover element and resetEmojiPop helper.
 */
export function cmpBuildEmojiPopover(
  onSelect: (ch: string) => void,
  onEscape: () => void,
): {emojiPop: HTMLElement; resetEmojiPop: () => void} {
  const emojiPop = cmpMakeEl('div', {
    class: 'imp-cmp-emoji-pop hidden',
    role: 'dialog',
    'aria-label': 'Emoji picker',
    'data-cmp-emoji-pop': '1',
  });

  const searchWrap = cmpMakeEl('div', {class: 'imp-cmp-emoji-search-wrap'});
  const searchInp = cmpMakeEl('input', {
    type: 'search',
    class: 'imp-cmp-emoji-search',
    'data-cmp-emoji-search': '1',
    placeholder: 'Search emoji or :shortcode:',
    'aria-label': 'Search emoji',
  });
  searchWrap.appendChild(searchInp);

  const tabsBar = cmpMakeEl('div', {
    class: 'imp-cmp-emoji-tabs',
    role: 'tablist',
    'data-cmp-emoji-tabs': '1',
  });
  const gridBody = cmpMakeEl('div', {
    class: 'imp-cmp-emoji-body',
    'data-cmp-emoji-grid': '1',
  });
  emojiPop.append(searchWrap, tabsBar, gridBody);

  let activeCat = 'recent';
  let selectedIdx = 0;

  const pickEmoji = (ch: string): void => {
    cmpRecordRecentEmoji(ch);
    cmpDismissPopover(emojiPop);
    onSelect(ch);
  };

  gridBody.addEventListener('mousedown', (e: MouseEvent) => {
    if ((e.target as HTMLElement | null)?.closest('.imp-cmp-emoji-btn')) {
      e.preventDefault();
    }
  });
  gridBody.addEventListener('click', (e: MouseEvent) => {
    const btn = (e.target as HTMLElement | null)?.closest<HTMLButtonElement>(
      '.imp-cmp-emoji-btn',
    );
    const ch = btn?.dataset.emoji;
    if (ch) pickEmoji(ch);
  });

  const syncSelected = (reveal = true): void => {
    const btns = Array.from(
      gridBody.querySelectorAll<HTMLButtonElement>('.imp-cmp-emoji-btn'),
    );
    if (!btns.length) return;
    selectedIdx = Math.max(0, Math.min(selectedIdx, btns.length - 1));
    btns.forEach((b, i) =>
      b.classList.toggle('is-selected', i === selectedIdx),
    );
    if (reveal) {
      btns[selectedIdx]?.scrollIntoView({block: 'nearest'});
    }
  };

  const renderGrid = (): void => {
    selectedIdx = 0;
    cmpRenderEmojiGrid(gridBody, tabsBar, searchInp.value, activeCat);
    syncSelected(false);
  };

  for (const cat of CMP_EMOJI_CATEGORIES) {
    const tb = cmpMakeEl(
      'button',
      {
        type: 'button',
        role: 'tab',
        class: `imp-cmp-emoji-tab${cat.id === activeCat ? ' active' : ''}`,
        'data-emoji-cat': cat.id,
        title: cat.label,
        'aria-label': cat.label,
      },
      cat.icon,
    );
    tb.addEventListener('mousedown', (e) => e.preventDefault());
    tb.addEventListener('click', () => {
      activeCat = cat.id;
      searchInp.value = '';
      renderGrid();
    });
    tabsBar.appendChild(tb);
  }

  searchInp.addEventListener('input', renderGrid);
  emojiPop.addEventListener('keydown', (e: KeyboardEvent) => {
    const btns = Array.from(
      gridBody.querySelectorAll<HTMLButtonElement>('.imp-cmp-emoji-btn'),
    );
    if (e.key === 'Escape') {
      e.preventDefault();
      e.stopPropagation();
      cmpDismissPopover(emojiPop);
      onEscape();
      return;
    }
    if (!btns.length) return;
    if (e.key === 'ArrowRight') {
      e.preventDefault();
      selectedIdx = (selectedIdx + 1) % btns.length;
      syncSelected();
    } else if (e.key === 'ArrowLeft') {
      e.preventDefault();
      selectedIdx = (selectedIdx - 1 + btns.length) % btns.length;
      syncSelected();
    } else if (e.key === 'ArrowDown') {
      e.preventDefault();
      selectedIdx = Math.min(btns.length - 1, selectedIdx + 8);
      syncSelected();
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      selectedIdx = Math.max(0, selectedIdx - 8);
      syncSelected();
    } else if (e.key === 'Enter') {
      e.preventDefault();
      const ch = btns[selectedIdx]?.dataset.emoji;
      if (ch) pickEmoji(ch);
    }
  });

  const resetEmojiPop = (): void => {
    activeCat = 'recent';
    searchInp.value = '';
    renderGrid();
    gridBody.scrollTop = 0;
    requestAnimationFrame(() => searchInp.focus());
  };

  // Defer building the ~360-button catalog DOM until the hidden popover opens (`resetEmojiPop`),
  // keeping unopened rich composers lightweight during window and thread switches.
  return {emojiPop, resetEmojiPop};
}
