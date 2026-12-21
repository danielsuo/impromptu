// Standard Unicode reaction catalog, validation, PK encoding & summary projection (100% OSS-pure).

import type { TableRowRecord } from '@imp/core/state.js';
import { normalizePrincipal } from './tokens.js';

export const TABLE_MESSAGE_REACTIONS = 'message_reactions' as const;
export const TABLE_REACTION_CATALOG = 'reaction_catalog' as const;
export const MAX_QUICK_REACTIONS = 6;
export const MAX_RECENT_REACTIONS = 24;
export const MAX_REACTION_KEY_BYTES = 128;
export const MAX_UNICODE_EMOJI_BYTES = 64;
export const MAX_UNICODE_EMOJI_SCALARS = 16;
export const MAX_REACTION_LABEL_BYTES = 80;
export const MAX_REACTION_IMAGE_URL_BYTES = 2048;
export const MAX_REACTION_DATA_URL_BYTES = 65_536;

export const DEFAULT_QUICK_REACTIONS: readonly string[] = Object.freeze([
  '👍', '❤️', '😂', '😮', '😢', '🙏',
]);

export type ReactionKind = 'unicode' | 'custom';

export interface SkinToneOption {
  readonly id: string;
  readonly modifier: string;
  readonly label: string;
  readonly sample: string;
}

export const SKIN_TONES: readonly SkinToneOption[] = Object.freeze([
  { id: 'default', modifier: '', label: 'Default skin tone', sample: '✋' },
  { id: 'light', modifier: '\u{1F3FB}', label: 'Light skin tone', sample: '✋🏻' },
  { id: 'medium-light', modifier: '\u{1F3FC}', label: 'Medium-light skin tone', sample: '✋🏼' },
  { id: 'medium', modifier: '\u{1F3FD}', label: 'Medium skin tone', sample: '✋🏽' },
  { id: 'medium-dark', modifier: '\u{1F3FE}', label: 'Medium-dark skin tone', sample: '✋🏾' },
  { id: 'dark', modifier: '\u{1F3FF}', label: 'Dark skin tone', sample: '✋🏿' },
]);

export interface EmojiCategoryDef {
  readonly id: string;
  readonly label: string;
  readonly icon: string;
}

export const EMOJI_CATEGORIES: readonly EmojiCategoryDef[] = Object.freeze([
  { id: 'smileys', label: 'Smileys & emotion', icon: '😀' },
  { id: 'people', label: 'People & body', icon: '👍' },
  { id: 'nature', label: 'Animals & nature', icon: '🐻' },
  { id: 'food', label: 'Food & drink', icon: '☕' },
  { id: 'travel', label: 'Travel & places', icon: '🚀' },
  { id: 'activities', label: 'Activities', icon: '🎉' },
  { id: 'objects', label: 'Objects', icon: '💡' },
  { id: 'symbols', label: 'Symbols', icon: '✅' },
  { id: 'flags', label: 'Flags', icon: '🏁' },
]);

export interface ReactionCatalogItem {
  readonly key: string;
  readonly kind: ReactionKind;
  readonly shortcode: string;
  readonly label: string;
  readonly category: string;
  readonly keywords: string;
  readonly imageUrl: string;
  readonly toneable: boolean;
  readonly provider: string;
}

export interface MergedReactionCatalog {
  readonly quick: readonly string[];
  readonly quickProvider: string;
  readonly providers: readonly string[];
  readonly customItems: readonly ReactionCatalogItem[];
  readonly byKey: ReadonlyMap<string, ReactionCatalogItem>;
  readonly sections: ReadonlyArray<{ readonly id: string; readonly label: string; readonly icon: string; readonly items: readonly ReactionCatalogItem[] }>;
}

export interface ReactionRowData {
  readonly pk: string;
  readonly messageId: string;
  readonly actor: string;
  readonly key: string;
  readonly kind: ReactionKind;
  readonly label: string;
  readonly imageUrl: string;
  readonly createdAt: number;
}

export interface ReactionSummary {
  readonly key: string;
  readonly kind: ReactionKind;
  readonly label: string;
  readonly imageUrl: string;
  readonly count: number;
  readonly actors: readonly string[];
  readonly firstCreatedAt: number;
  readonly viewerReacted: boolean;
  readonly viewerPks: readonly string[];
}

export interface OptimisticReaction {
  readonly messageId: string;
  readonly key: string;
  readonly kind: ReactionKind;
  readonly actor: string;
  readonly desired: boolean;
  readonly label: string;
  readonly imageUrl: string;
  readonly createdAt: number;
}

// Compact packed standard Unicode dataset: `emoji|shortcode|keywords` (prefix `*` = skin-tone capable).
const RAW_CATALOG: Readonly<Record<string, readonly string[]>> = {
  smileys: [
    '😀|grinning|smile happy joy', '😃|smiley|happy smile open', '😄|smile|happy laugh glad',
    '😁|grin|beam happy teeth', '😆|laughing|lol xd haha', '😅|sweat_smile|relief phew nervous',
    '🤣|rofl|laugh floor hilarious', '😂|joy|laugh tears lol cry', '🙂|slightly_smiling|ok polite',
    '🙃|upside_down|sarcasm silly', '😉|wink|flirt joke', '😊|blush|warm happy thanks',
    '😇|innocent|angel halo good', '🥰|smiling_hearts|love adore', '😍|heart_eyes|love crush awesome',
    '🤩|star_struck|wow amazing excited', '😘|kissing_heart|kiss love', '😋|yum|tasty delicious',
    '😜|stuck_out_tongue_wink|playful joke', '🤪|zany|wild crazy silly', '🤨|raised_eyebrow|skeptical hmm',
    '🧐|monocle|inspect curious examine', '🤓|nerd|geek smart glasses', '😎|sunglasses|cool nice',
    '🥳|partying|celebrate party birthday', '😏|smirk|sly', '😒|unamused|meh side eye',
    '😞|disappointed|sad', '😔|pensive|sad thoughtful', '😟|worried|concern',
    '😕|confused|unsure', '🙁|frowning|sad', '😣|persevere|struggle',
    '😫|tired|exhausted', '🥺|pleading|please puppy', '😢|cry|sad tear',
    '😭|sob|crying sad', '😤|triumph|huff frustrated', '😠|angry|mad',
    '😡|rage|furious mad', '🤯|exploding_head|mind blown shocked', '😳|flushed|embarrassed',
    '🥵|hot|heat sweating', '🥶|cold|freezing', '😱|scream|shocked horror',
    '😨|fearful|scared', '😰|cold_sweat|anxious', '🤗|hugs|hug support',
    '🤔|thinking|hmm consider question', '🫡|salute|aye respect yes', '🤭|hand_over_mouth|oops giggle',
    '🤫|shushing|quiet secret', '🫠|melting|awkward overwhelmed', '😶|no_mouth|silent speechless',
    '😐|neutral|blank', '😑|expressionless|deadpan', '😬|grimacing|awkward yikes',
    '🙄|roll_eyes|whatever', '😯|hushed|surprised', '😮|open_mouth|wow surprised oh',
    '😲|astonished|shocked', '🥱|yawning|sleepy bored', '😴|sleeping|zzz tired',
    '😌|relieved|calm', '🤤|drooling|want', '🥴|woozy|dizzy',
    '🤒|thermometer|sick ill', '🤕|head_bandage|hurt', '🤢|nauseated|sick',
    '🤧|sneezing|sick', '😵|dizzy_face|confused', '🤠|cowboy|yeehaw',
    '🥸|disguised|incognito', '😈|smiling_imp|devil mischief', '💀|skull|dead lol',
    '👻|ghost|boo spooky', '👽|alien|ufo', '🤖|robot|bot ai agent',
    '💩|poop|bug mess', '❤️|heart|love red like', '🧡|orange_heart|love',
    '💛|yellow_heart|love', '💚|green_heart|love', '💙|blue_heart|love',
    '💜|purple_heart|love', '🖤|black_heart|love', '🤍|white_heart|love',
    '💔|broken_heart|sad', '❤️‍🔥|heart_on_fire|passion love', '💕|two_hearts|love',
    '💖|sparkling_heart|love', '💯|100|hundred agree exact', '💥|boom|explode crash',
    '💫|dizzy|sparkle', '💦|sweat_drops|water', '💨|dash|fast',
    '💬|speech_balloon|chat comment', '💭|thought_balloon|think', '💤|zzz|sleep',
  ],
  people: [
    '*👍|thumbsup|yes ok approve like +1 lgtm', '*👎|thumbsdown|no reject -1',
    '*👏|clap|applause bravo congrats', '*🙌|raised_hands|hooray praise yay',
    '*🫶|heart_hands|love thanks', '*🤝|handshake|deal agree',
    '*🙏|pray|thanks please gratitude', '*👋|wave|hi hello bye',
    '*🤚|raised_back_of_hand|stop', '*✋|raised_hand|high five stop',
    '*🖖|vulcan|spock', '*👌|ok_hand|okay perfect',
    '*🤌|pinched_fingers|chef', '*🤏|pinching_hand|tiny small',
    '*✌️|v|peace victory', '*🤞|crossed_fingers|luck hope',
    '*🤟|love_you|ily', '*🤘|metal|rock',
    '*🤙|call_me|shaka', '*👈|point_left|left',
    '*👉|point_right|right', '*👆|point_up_2|up above',
    '*👇|point_down|down below', '*☝️|point_up|one note',
    '*✊|fist|power', '*👊|punch|bump',
    '*💪|muscle|strong flex', '*✍️|writing_hand|write note',
    '🧠|brain|smart think idea', '👀|eyes|look watching review seen',
    '👁️|eye|see watch', '🗣️|speaking_head|talk say',
    '*🙋|raising_hand|question me', '*🤦|facepalm|oops',
    '*🤷|shrug|idk dunno', '*🙇|bow|sorry thanks',
    '*🧑‍💻|technologist|code dev engineer', '*🧑‍🔬|scientist|research',
    '*🧑‍🚀|astronaut|space launch', '*💃|dancer|dance party',
    '*🕺|man_dancing|dance party', '*🏃|runner|run fast',
  ],
  nature: [
    '🐶|dog|puppy pet', '🐱|cat|kitty pet', '🐭|mouse|pet', '🦊|fox|animal',
    '🐻|bear|animal', '🐼|panda|animal', '🐨|koala|animal', '🦁|lion|animal',
    '🐸|frog|animal', '🐵|monkey|animal', '🙈|see_no_evil|oops hide',
    '🙉|hear_no_evil|ignore', '🙊|speak_no_evil|oops', '🐧|penguin|linux',
    '🐦|bird|animal', '🦉|owl|wise night', '🦆|duck|rubber', '🦄|unicorn|magic',
    '🐝|bee|honey swarm', '🐛|bug|insect issue', '🦋|butterfly|nature',
    '🐌|snail|slow', '🐞|ladybug|bug', '🐢|turtle|slow', '🐍|snake|python',
    '🦖|t_rex|dino', '🐙|octopus|animal', '🦀|crab|rust', '🐳|whale|ocean',
    '🐬|dolphin|ocean', '🌸|cherry_blossom|flower', '🌹|rose|flower',
    '🌻|sunflower|flower', '🌱|seedling|grow new', '🌿|herb|green',
    '🍀|four_leaf_clover|luck', '🍁|maple_leaf|fall', '🔥|fire|hot lit flame',
    '✨|sparkles|shine new magic clean', '⭐|star|favorite', '🌟|star2|glow',
    '⚡|zap|lightning fast', '☀️|sunny|sun', '🌈|rainbow|color',
    '☁️|cloud|weather', '❄️|snowflake|cold freeze', '🌊|ocean|wave',
    '🌙|crescent_moon|night', '🌍|earth|world global',
  ],
  food: [
    '☕|coffee|cafe morning', '🍵|tea|green', '🧋|bubble_tea|boba',
    '🍺|beer|drink', '🍻|beers|cheers', '🥂|champagne_glass|cheers toast',
    '🍷|wine|drink', '🥤|cup_with_straw|soda', '🍎|apple|fruit',
    '🍋|lemon|fruit', '🍌|banana|fruit', '🍉|watermelon|fruit',
    '🍓|strawberry|fruit', '🥑|avocado|food', '🌶️|hot_pepper|spicy',
    '🍕|pizza|food', '🍔|hamburger|burger', '🌮|taco|food',
    '🍜|ramen|noodles', '🍣|sushi|food',
    '🍿|popcorn|watch drama', '🍩|doughnut|donut', '🍪|cookie|sweet',
    '🎂|birthday|cake party', '🍰|cake|dessert', '🍫|chocolate|sweet',
    '🍦|icecream|sweet', '🧁|cupcake|sweet', '🥐|croissant|bread',
  ],
  travel: [
    '🚀|rocket|launch ship deploy fast', '🛸|flying_saucer|ufo', '✈️|airplane|flight travel',
    '🚢|ship|release boat', '🚗|car|drive', '🚲|bike|cycle',
    '🚂|train|release', '🏠|house|home', '🏢|office|work',
    '🏔️|mountain|peak', '🏖️|beach|vacation', '🏕️|camping|outdoors',
    '🗺️|world_map|map', '🧭|compass|direction', '⏰|alarm_clock|time',
    '⏳|hourglass|wait pending', '⏱️|stopwatch|timer perf', '🛑|stop_sign|stop block',
    '🚧|construction|wip work', '⚓|anchor|stable',
  ],
  activities: [
    '🎉|tada|party celebrate congrats ship', '🎊|confetti_ball|celebrate',
    '🎈|balloon|party', '🎁|gift|present', '🏆|trophy|win award',
    '🥇|first_place|gold win', '🥈|second_place|silver', '🥉|third_place|bronze',
    '🏅|medal|award', '🎯|dart|target goal bullseye', '🎮|video_game|game',
    '🎲|game_die|random', '🧩|puzzle_piece|plugin piece', '🎨|art|design ui',
    '🎵|musical_note|music', '🎶|notes|music', '🎤|microphone|mic',
    '🎬|clapper|video', '⚽|soccer|sport', '🏀|basketball|sport',
    '🎾|tennis|sport', '🎸|guitar|music', '🪄|magic_wand|magic',
  ],
  objects: [
    '💡|bulb|idea tip', '🔍|mag|search inspect', '🔎|mag_right|search',
    '📌|pushpin|pin', '📍|round_pushpin|location', '📎|paperclip|attach',
    '🔗|link|url', '📝|memo|note write doc', '📄|page|file doc',
    '📚|books|docs read', '📖|book|read', '📋|clipboard|copy list',
    '📊|bar_chart|metrics chart', '📈|chart_up|growth trend', '📉|chart_down|drop',
    '📅|calendar|date', '📁|folder|dir', '🗑️|wastebasket|delete trash',
    '🔒|lock|secure', '🔓|unlock|open', '🔑|key|auth',
    '🛡️|shield|security safe', '🔧|wrench|fix tool', '🔨|hammer|build',
    '🛠️|hammer_and_wrench|tools fix', '⚙️|gear|settings config', '🧪|test_tube|test experiment',
    '🔬|microscope|debug inspect', '💻|laptop|computer code', '🖥️|desktop|screen',
    '📱|iphone|phone mobile', '⌨️|keyboard|type', '🖨️|printer|print',
    '📦|package|box bundle', '🏷️|label|tag', '🔔|bell|notify alert',
    '🔕|no_bell|mute', '📣|mega|announce', '💎|gem|diamond quality',
    '🧹|broom|clean', '🧯|fire_extinguisher|hotfix', '🩺|stethoscope|health',
    '💰|moneybag|cost', '🪙|coin|token',
  ],
  symbols: [
    '✅|white_check_mark|check done pass yes ok', '✔️|heavy_check_mark|check done',
    '☑️|ballot_box_with_check|check', '❌|x|no fail error cross',
    '❎|negative_squared_cross_mark|no', '➕|plus|add', '➖|minus|remove',
    '❓|question|why what help', '❔|grey_question|question',
    '❗|exclamation|important alert', '‼️|bangbang|urgent',
    '⚠️|warning|caution warn', '🚫|no_entry_sign|blocked forbidden',
    '🔴|red_circle|red fail', '🟠|orange_circle|orange', '🟡|yellow_circle|yellow warn',
    '🟢|green_circle|green ok', '🔵|blue_circle|blue', '🟣|purple_circle|purple',
    '⚪|white_circle|white', '⚫|black_circle|black', '⬆️|arrow_up|up',
    '⬇️|arrow_down|down', '⬅️|arrow_left|left', '➡️|arrow_right|right',
    '🔄|arrows_counterclockwise|refresh sync retry', '♻️|recycle|reuse',
    'ℹ️|information|info', '🆕|new|fresh', '🆙|up|upgrade',
    '🆗|ok|okay', '🆒|cool|nice', '♾️|infinity|forever',
    '1️⃣|one|1 first', '2️⃣|two|2 second', '3️⃣|three|3 third',
    '✳️|eight_spoked_asterisk|star', '❇️|sparkle|shine',
  ],
  flags: [
    '🏁|checkered_flag|finish done', '🚩|triangular_flag|red flag warning',
    '🎌|crossed_flags|flag', '🏴|black_flag|flag', '🏳️|white_flag|flag',
    '🏳️‍🌈|rainbow_flag|pride', '🇺🇸|flag_us|usa united states',
    '🇬🇧|flag_gb|uk britain', '🇨🇦|flag_ca|canada', '🇩🇪|flag_de|germany',
    '🇫🇷|flag_fr|france', '🇯🇵|flag_jp|japan', '🇰🇷|flag_kr|korea',
    '🇦🇺|flag_au|australia', '🇮🇳|flag_in|india', '🇧🇷|flag_br|brazil',
    '🇨🇭|flag_ch|switzerland', '🇸🇬|flag_sg|singapore', '🇳🇱|flag_nl|netherlands',
    '🇸🇪|flag_se|sweden',
  ],
};

function buildStandardCatalog(): readonly ReactionCatalogItem[] {
  const out: ReactionCatalogItem[] = [];
  const seen = new Set<string>();
  for (const cat of EMOJI_CATEGORIES) {
    const entries = RAW_CATALOG[cat.id] ?? [];
    for (const raw of entries) {
      const toneFlag = raw.startsWith('*');
      const body = toneFlag ? raw.slice(1) : raw;
      const [emoji, code, kw] = body.split('|');
      if (!emoji || !code || seen.has(emoji)) continue;
      seen.add(emoji);
      const label = code.replace(/_/g, ' ');
      out.push(Object.freeze({
        key: emoji,
        kind: 'unicode',
        shortcode: `:${code}:`,
        label,
        category: cat.id,
        keywords: `${code} ${label} ${kw ?? ''}`.toLowerCase(),
        imageUrl: '',
        toneable: toneFlag,
        provider: 'unicode',
      }));
    }
  }
  return Object.freeze(out);
}

export const STANDARD_EMOJI_CATALOG: readonly ReactionCatalogItem[] = buildStandardCatalog();
const STANDARD_BY_KEY: ReadonlyMap<string, ReactionCatalogItem> = new Map(
  STANDARD_EMOJI_CATALOG.map((it) => [it.key, it]),
);

const SKIN_TONE_RE = /[\u{1F3FB}-\u{1F3FF}]/gu;
const VALID_TONE_SET = new Set(SKIN_TONES.map((t) => t.modifier));

export function normalizeSkinTone(raw: unknown): string {
  return typeof raw === 'string' && VALID_TONE_SET.has(raw) ? raw : '';
}

/** Applies a Fitzpatrick skin-tone modifier to a toneable Unicode emoji (handles `FE0F` & ZWJ). */
export function applySkinTone(emoji: string, modifier: string, toneable?: boolean): string {
  const mod = normalizeSkinTone(modifier);
  const stripped = emoji.replace(SKIN_TONE_RE, '');
  const canTone = toneable ?? STANDARD_BY_KEY.get(stripped)?.toneable ?? false;
  if (!canTone || !mod) return stripped;
  const zwjIdx = stripped.indexOf('\u200D');
  if (zwjIdx > 0) {
    const head = stripped.slice(0, zwjIdx).replace(/\uFE0F$/, '');
    return `${head}${mod}${stripped.slice(zwjIdx)}`;
  }
  // Remove trailing VS16 before inserting modifier (Unicode UTS #51: `✌️` -> `✌🏽`).
  return `${stripped.replace(/\uFE0F$/, '')}${mod}`;
}

const UTF8 = new TextEncoder();
const UTF8_DEC = new TextDecoder('utf-8', { fatal: true });

function hexEncode(bytes: Uint8Array): string {
  let out = '';
  for (let i = 0; i < bytes.length; i++) {
    out += bytes[i]!.toString(16).padStart(2, '0');
  }
  return out;
}

function hexDecodeUtf8(hex: string): string | null {
  if (!hex || hex.length % 2 !== 0 || !/^[0-9a-f]+$/.test(hex)) return null;
  const buf = new Uint8Array(hex.length / 2);
  for (let i = 0; i < buf.length; i++) {
    buf[i] = Number(`0x${hex.slice(i * 2, i * 2 + 2)}`);
  }
  try { return UTF8_DEC.decode(buf); } catch { return null; }
}

/** Deterministic ASCII PK matching Rust `impromptu_swarm::reaction_row_pk`. */
export function reactionRowPk(messageId: string, actor: string, reactionKey: string): string {
  const mLen = UTF8.encode(messageId).byteLength;
  const aLen = UTF8.encode(actor).byteLength;
  return `rx:${mLen}:${messageId}:${aLen}:${actor}:${hexEncode(UTF8.encode(reactionKey))}`;
}

/** Parses a PK produced by `reactionRowPk`. */
export function parseReactionRowPk(pk: string): { readonly messageId: string; readonly actor: string; readonly key: string } | null {
  if (!pk.startsWith('rx:')) return null;
  const bytes = UTF8.encode(pk);
  const readLen = (pos: number): [number, number] | null => {
    let end = pos;
    while (end < bytes.length && bytes[end] !== 0x3a) end++;
    if (end === pos || end >= bytes.length) return null;
    const s = UTF8_DEC.decode(bytes.subarray(pos, end));
    if (!/^[1-9]\d*$/.test(s)) return null;
    return [Number(s), end + 1];
  };
  const m = readLen(3);
  if (!m || m[1] + m[0] >= bytes.length || bytes[m[1] + m[0]] !== 0x3a) return null;
  const a = readLen(m[1] + m[0] + 1);
  if (!a || a[1] + a[0] >= bytes.length || bytes[a[1] + a[0]] !== 0x3a) return null;
  try {
    const messageId = UTF8_DEC.decode(bytes.subarray(m[1], m[1] + m[0]));
    const actor = UTF8_DEC.decode(bytes.subarray(a[1], a[1] + a[0]));
    const key = hexDecodeUtf8(UTF8_DEC.decode(bytes.subarray(a[1] + a[0] + 1)));
    if (!key || reactionRowPk(messageId, actor, key) !== pk) return null;
    return { messageId, actor, key };
  } catch {
    return null;
  }
}

function hasControlChar(s: string): boolean {
  for (let i = 0; i < s.length; i++) {
    const c = s.charCodeAt(i);
    if (c <= 0x1f || (c >= 0x7f && c <= 0x9f)) return true;
  }
  return false;
}

function isRI(cp: number): boolean { return cp >= 0x1f1e6 && cp <= 0x1f1ff; }
function isTone(cp: number): boolean { return cp >= 0x1f3fb && cp <= 0x1f3ff; }
function isEmojiBase(cp: number): boolean {
  if (isRI(cp) || isTone(cp)) return false;
  return cp === 0x00a9 || cp === 0x00ae || cp === 0x203c || cp === 0x2049
    || cp === 0x2122 || cp === 0x2139 || (cp >= 0x2194 && cp <= 0x2199)
    || cp === 0x21a9 || cp === 0x21aa || cp === 0x231a || cp === 0x231b
    || cp === 0x2328 || cp === 0x23cf || (cp >= 0x23e9 && cp <= 0x23f3)
    || (cp >= 0x23f8 && cp <= 0x23fa) || cp === 0x24c2 || cp === 0x25aa || cp === 0x25ab
    || cp === 0x25b6 || cp === 0x25c0 || (cp >= 0x25fb && cp <= 0x25fe)
    || (cp >= 0x2600 && cp <= 0x27bf) || cp === 0x2934 || cp === 0x2935
    || (cp >= 0x2b05 && cp <= 0x2b07) || cp === 0x2b1b || cp === 0x2b1c
    || cp === 0x2b50 || cp === 0x2b55 || cp === 0x3030 || cp === 0x303d
    || cp === 0x3297 || cp === 0x3299 || (cp >= 0x1f000 && cp <= 0x1f02f)
    || (cp >= 0x1f0a0 && cp <= 0x1f0ff) || (cp >= 0x1f170 && cp <= 0x1f19a)
    || (cp >= 0x1f201 && cp <= 0x1f251) || (cp >= 0x1f300 && cp <= 0x1faff);
}

function isValidSegment(cps: readonly number[]): boolean {
  const base = cps[0];
  if (base === undefined || !isEmojiBase(base)) return false;
  if (cps.length === 1) return true;
  if (cps.length === 2) return cps[1] === 0xfe0f || isTone(cps[1]!);
  if (cps.length === 3) {
    return (isTone(cps[1]!) && cps[2] === 0xfe0f) || (cps[1] === 0xfe0f && isTone(cps[2]!));
  }
  return false;
}

export function isValidUnicodeEmoji(raw: string): boolean {
  if (!raw || hasControlChar(raw) || /\s/.test(raw)) return false;
  if (UTF8.encode(raw).byteLength > MAX_UNICODE_EMOJI_BYTES) return false;
  const cps = Array.from(raw, (ch) => ch.codePointAt(0)!);
  if (cps.length === 0 || cps.length > MAX_UNICODE_EMOJI_SCALARS) return false;
  const c0 = cps[0]!;
  if ((c0 >= 0x30 && c0 <= 0x39) || c0 === 0x23 || c0 === 0x2a) {
    return (cps.length === 2 && cps[1] === 0x20e3)
      || (cps.length === 3 && cps[1] === 0xfe0f && cps[2] === 0x20e3);
  }
  if (isRI(c0)) return cps.length === 2 && isRI(cps[1]!);
  if (c0 === 0x1f3f4 && cps.length >= 3 && cps[cps.length - 1] === 0xe007f) {
    const tags = cps.slice(1, -1);
    return tags.length >= 1 && tags.length <= 6 && tags.every((t) => t >= 0xe0020 && t <= 0xe007e);
  }
  const parts = raw.split('\u200D');
  if (parts.length > 6) return false;
  return parts.every((p) => p.length > 0 && isValidSegment(Array.from(p, (ch) => ch.codePointAt(0)!)));
}

const PROVIDER_RE = /^[a-z0-9][a-z0-9_-]{0,31}$/;
const CUSTOM_ID_RE = /^[A-Za-z0-9._-]{1,80}$/;

export function validateReactionKey(raw: string): { readonly key: string; readonly kind: ReactionKind } | null {
  if (typeof raw !== 'string' || hasControlChar(raw)) return null;
  const t = raw.trim();
  if (!t || UTF8.encode(t).byteLength > MAX_REACTION_KEY_BYTES) return null;
  if (t.startsWith('custom:')) {
    const rest = t.slice(7);
    const colon = rest.indexOf(':');
    if (colon <= 0) return null;
    const provider = rest.slice(0, colon);
    const id = rest.slice(colon + 1);
    if (!PROVIDER_RE.test(provider) || !CUSTOM_ID_RE.test(id) || id === '.' || id === '..') return null;
    return { key: `custom:${provider}:${id}`, kind: 'custom' };
  }
  return isValidUnicodeEmoji(t) ? { key: t, kind: 'unicode' } : null;
}

const SAFE_REL_PREFIXES = ['/api/blobs/', '/api/reactions/', '/plugin-assets/'] as const;
const SAFE_DATA_PREFIXES = [
  'data:image/png;base64,',
  'data:image/gif;base64,',
  'data:image/webp;base64,',
  'data:image/jpeg;base64,',
] as const;

/** Fail-closed custom reaction image URL sanitizer (mirrors Rust `sanitize_reaction_image_url`). */
export function sanitizeReactionImageUrl(raw: unknown): string {
  if (typeof raw !== 'string' || hasControlChar(raw)) return '';
  const t = raw.trim();
  if (!t || /\s|\\/.test(t)) return '';
  if (t.startsWith('/')) {
    if (t.startsWith('//') || t.length > MAX_REACTION_IMAGE_URL_BYTES) return '';
    if (!SAFE_REL_PREFIXES.some((p) => t.startsWith(p))) return '';
    const pathPart = t.split(/[?#]/, 1)[0] ?? '';
    const lp = pathPart.toLowerCase();
    if (lp.includes('%2e') || lp.includes('%2f') || lp.includes('%5c')) return '';
    if (pathPart.split('/').some((seg) => seg === '..' || seg === '.')) return '';
    return t;
  }
  const lower = t.toLowerCase();
  if (lower.startsWith('data:')) {
    if (t.length > MAX_REACTION_DATA_URL_BYTES) return '';
    const pref = SAFE_DATA_PREFIXES.find((p) => lower.startsWith(p));
    if (!pref) return '';
    const payload = t.slice(pref.length);
    return payload.length > 0 && /^[A-Za-z0-9+/=]+$/.test(payload) ? t : '';
  }
  if (lower.startsWith('https://')) {
    if (t.length > MAX_REACTION_IMAGE_URL_BYTES) return '';
    const auth = (lower.slice(8).split(/[/?#]/, 1)[0] ?? '');
    if (!auth || auth.includes('@')) return '';
    const cIdx = auth.lastIndexOf(':');
    const host = cIdx >= 0 ? auth.slice(0, cIdx) : auth;
    const port = cIdx >= 0 ? auth.slice(cIdx + 1) : '';
    if (cIdx >= 0 && !/^\d+$/.test(port)) return '';
    if (!host.includes('.') || host.startsWith('.') || host.endsWith('.') || host.includes('..')) return '';
    if (!/^[a-z0-9.-]+$/.test(host)) return '';
    return t;
  }
  return '';
}

export function sanitizeReactionLabel(raw: unknown): string {
  if (typeof raw !== 'string' || hasControlChar(raw)) return '';
  const t = raw.trim();
  return UTF8.encode(t).byteLength <= MAX_REACTION_LABEL_BYTES ? t : '';
}

export function defaultCustomShortcode(key: string): string {
  const id = key.slice(key.lastIndexOf(':') + 1) || 'emoji';
  return `:${id}:`;
}

/** Merges default standard Unicode emojis with plugin-contributed `reaction_catalog` Store rows. */
export function mergeReactionCatalog(rows: readonly TableRowRecord[]): MergedReactionCatalog {
  const byKey = new Map<string, ReactionCatalogItem>(STANDARD_BY_KEY);
  const customItems: ReactionCatalogItem[] = [];
  const providers = new Set<string>();
  const quickByProv = new Map<string, { updatedAt: number; ranked: Array<[number, string]> }>();

  const parsed: Array<{ row: ReactionCatalogItem; sortOrder: number; quickRank: number; updatedAt: number }> = [];
  for (const rec of rows) {
    const f = rec.fields;
    const provider = typeof f['provider'] === 'string' ? f['provider'].trim() : '';
    if (!PROVIDER_RE.test(provider)) continue;
    const v = validateReactionKey(typeof f['reaction_key'] === 'string' ? f['reaction_key'] : '');
    if (!v) continue;
    const shortcode = sanitizeReactionLabel(f['shortcode'])
      || (v.kind === 'custom' ? defaultCustomShortcode(v.key) : (STANDARD_BY_KEY.get(v.key)?.shortcode ?? ''));
    const label = sanitizeReactionLabel(f['label'])
      || shortcode.replace(/^:+|:+$/g, '').replace(/[_-]+/g, ' ')
      || v.key;
    const category = typeof f['category'] === 'string' && f['category'].trim()
      ? f['category'].trim().toLowerCase()
      : (v.kind === 'custom' ? 'custom' : 'smileys');
    const kw = typeof f['keywords'] === 'string' && !hasControlChar(f['keywords'])
      ? f['keywords'].trim().toLowerCase()
      : '';
    const imageUrl = v.kind === 'custom' ? sanitizeReactionImageUrl(f['image_url']) : '';
    const quickRank = typeof f['quick_rank'] === 'number' && Number.isInteger(f['quick_rank'])
      ? f['quick_rank']
      : -1;
    const sortOrder = typeof f['sort_order'] === 'number' && Number.isFinite(f['sort_order'])
      ? f['sort_order']
      : 0;
    const updatedAt = typeof f['updated_at'] === 'number' && Number.isFinite(f['updated_at'])
      ? f['updated_at']
      : 0;
    providers.add(provider);
    const item: ReactionCatalogItem = {
      key: v.key,
      kind: v.kind,
      shortcode,
      label,
      category,
      keywords: `${shortcode} ${label} ${kw}`.toLowerCase(),
      imageUrl,
      toneable: v.kind === 'unicode' && (STANDARD_BY_KEY.get(v.key)?.toneable ?? false),
      provider,
    };
    parsed.push({ row: item, sortOrder, quickRank, updatedAt });
    if (quickRank >= 0 && quickRank < MAX_QUICK_REACTIONS) {
      let slot = quickByProv.get(provider);
      if (!slot) { slot = { updatedAt: 0, ranked: [] }; quickByProv.set(provider, slot); }
      if (updatedAt > slot.updatedAt) slot.updatedAt = updatedAt;
      slot.ranked.push([quickRank, v.key]);
    }
  }

  parsed.sort((a, b) =>
    a.row.provider.localeCompare(b.row.provider)
    || a.sortOrder - b.sortOrder
    || a.row.shortcode.localeCompare(b.row.shortcode)
    || a.row.key.localeCompare(b.row.key),
  );

  for (const { row } of parsed) {
    if (row.kind === 'custom') {
      if (!byKey.has(row.key)) customItems.push(row);
      byKey.set(row.key, row);
    } else if (!byKey.has(row.key)) {
      byKey.set(row.key, row);
    }
  }

  let quickProvider = 'unicode';
  const quick: string[] = [];
  let bestProv: string | null = null;
  let bestTs = -1;
  for (const [prov, slot] of quickByProv) {
    if (slot.updatedAt > bestTs || (slot.updatedAt === bestTs && (bestProv === null || prov < bestProv))) {
      bestTs = slot.updatedAt;
      bestProv = prov;
    }
  }
  if (bestProv !== null) {
    const ranked = [...quickByProv.get(bestProv)!.ranked].sort((a, b) => a[0] - b[0] || a[1].localeCompare(b[1]));
    for (const [, k] of ranked) {
      if (quick.length >= MAX_QUICK_REACTIONS) break;
      if (!quick.includes(k)) quick.push(k);
    }
    if (quick.length > 0) quickProvider = bestProv;
  }
  for (const fb of DEFAULT_QUICK_REACTIONS) {
    if (quick.length >= MAX_QUICK_REACTIONS) break;
    if (!quick.includes(fb)) quick.push(fb);
  }

  const sections: Array<{ id: string; label: string; icon: string; items: ReactionCatalogItem[] }> = [];
  if (customItems.length > 0) {
    sections.push({ id: 'custom', label: 'Custom', icon: '✦', items: customItems });
  }
  const byCat = new Map<string, ReactionCatalogItem[]>();
  for (const it of STANDARD_EMOJI_CATALOG) {
    let arr = byCat.get(it.category);
    if (!arr) { arr = []; byCat.set(it.category, arr); }
    arr.push(it);
  }
  for (const cat of EMOJI_CATEGORIES) {
    const items = byCat.get(cat.id);
    if (items && items.length > 0) sections.push({ id: cat.id, label: cat.label, icon: cat.icon, items });
  }

  return {
    quick,
    quickProvider,
    providers: Array.from(providers).sort(),
    customItems,
    byKey,
    sections,
  };
}

export function searchEmojiCatalog(catalog: MergedReactionCatalog, rawQuery: string): readonly ReactionCatalogItem[] {
  const q = rawQuery.trim().toLowerCase().replace(/^:+|:+$/g, '');
  if (!q) return [];
  const terms = q.split(/\s+/).filter(Boolean);
  const scored: Array<{ score: number; item: ReactionCatalogItem }> = [];
  const all = catalog.customItems.length > 0
    ? [...catalog.customItems, ...STANDARD_EMOJI_CATALOG]
    : STANDARD_EMOJI_CATALOG;
  for (const item of all) {
    if (item.key === rawQuery.trim()) { scored.push({ score: 0, item }); continue; }
    const sc = item.shortcode.slice(1, -1).toLowerCase();
    const hay = `${sc} ${item.label.toLowerCase()} ${item.keywords}`;
    if (!terms.every((t) => hay.includes(t))) continue;
    const score = sc === q ? 1 : sc.startsWith(q) ? 2 : item.label.toLowerCase().startsWith(q) ? 3 : 4;
    scored.push({ score, item });
  }
  scored.sort((a, b) => a.score - b.score || a.item.shortcode.localeCompare(b.item.shortcode));
  return scored.map((s) => s.item);
}

export function parseReactionRow(rec: TableRowRecord): ReactionRowData | null {
  const f = rec.fields;
  const messageId = typeof f['message_id'] === 'string' ? f['message_id'].trim() : '';
  const actor = typeof f['actor'] === 'string' ? f['actor'].trim() : '';
  const rawKey = typeof f['reaction_key'] === 'string' ? f['reaction_key'] : '';
  if (!messageId || !actor) return null;
  const v = validateReactionKey(rawKey);
  if (!v) return null;
  const createdAt = typeof f['created_at'] === 'number' && Number.isFinite(f['created_at']) ? f['created_at'] : 0;
  return {
    pk: String(rec.pk),
    messageId,
    actor,
    key: v.key,
    kind: v.kind,
    label: sanitizeReactionLabel(f['label']),
    imageUrl: v.kind === 'custom' ? sanitizeReactionImageUrl(f['image_url']) : '',
    createdAt,
  };
}

export function isViewerActor(actor: string, selfId: string): boolean {
  const p = normalizePrincipal(actor, selfId);
  return p.kind === 'human' && p.id === selfId;
}

/** Projects Store `message_reactions` rows + optimistic overrides into deterministic per-message summaries. */
export function summarizeReactions(
  rows: readonly TableRowRecord[],
  selfId: string,
  optimistic: ReadonlyMap<string, OptimisticReaction>,
  catalogByKey?: ReadonlyMap<string, ReactionCatalogItem>,
): ReadonlyMap<string, readonly ReactionSummary[]> {
  interface Bucket {
    kind: ReactionKind;
    label: string;
    imageUrl: string;
    firstCreatedAt: number;
    actors: Map<string, number>;
    viewerPks: Set<string>;
    viewerReacted: boolean;
  }
  const byMsg = new Map<string, Map<string, Bucket>>();
  const getBucket = (msgId: string, key: string, kind: ReactionKind, ts: number): Bucket => {
    let mm = byMsg.get(msgId);
    if (!mm) { mm = new Map(); byMsg.set(msgId, mm); }
    let b = mm.get(key);
    if (!b) {
      b = { kind, label: '', imageUrl: '', firstCreatedAt: ts, actors: new Map(), viewerPks: new Set(), viewerReacted: false };
      mm.set(key, b);
    } else if (ts < b.firstCreatedAt) {
      b.firstCreatedAt = ts;
    }
    return b;
  };

  for (const rec of rows) {
    const r = parseReactionRow(rec);
    if (!r) continue;
    const isSelf = isViewerActor(r.actor, selfId);
    const opt = isSelf ? optimistic.get(`${r.messageId}\0${r.key}`) : undefined;
    if (opt && !opt.desired) continue;
    const b = getBucket(r.messageId, r.key, r.kind, r.createdAt);
    if (!b.label && r.label) b.label = r.label;
    if (!b.imageUrl && r.imageUrl) b.imageUrl = r.imageUrl;
    const actorKey = isSelf ? `self:${selfId}` : r.actor;
    const prev = b.actors.get(actorKey);
    if (prev === undefined || r.createdAt < prev) b.actors.set(actorKey, r.createdAt);
    if (isSelf) {
      b.viewerReacted = true;
      b.viewerPks.add(r.pk);
    }
  }

  for (const opt of optimistic.values()) {
    if (!opt.desired) continue;
    const b = getBucket(opt.messageId, opt.key, opt.kind, opt.createdAt);
    if (!b.label && opt.label) b.label = opt.label;
    if (!b.imageUrl && opt.imageUrl) b.imageUrl = opt.imageUrl;
    const actorKey = `self:${selfId}`;
    if (!b.actors.has(actorKey)) b.actors.set(actorKey, opt.createdAt);
    b.viewerReacted = true;
  }

  const out = new Map<string, readonly ReactionSummary[]>();
  for (const [msgId, mm] of byMsg) {
    const list: ReactionSummary[] = [];
    for (const [key, b] of mm) {
      if (b.actors.size === 0) continue;
      const ordered = Array.from(b.actors.entries())
        .sort((a, c) => a[1] - c[1] || a[0].localeCompare(c[0]))
        .map(([a]) => (a === `self:${selfId}` ? `human:${selfId}` : a));
      const cat = catalogByKey?.get(key);
      const label = b.label || cat?.shortcode || (b.kind === 'custom' ? defaultCustomShortcode(key) : '');
      const imageUrl = b.kind === 'custom' ? (b.imageUrl || cat?.imageUrl || '') : '';
      list.push({
        key,
        kind: b.kind,
        label,
        imageUrl,
        count: ordered.length,
        actors: ordered,
        firstCreatedAt: b.firstCreatedAt,
        viewerReacted: b.viewerReacted,
        viewerPks: Array.from(b.viewerPks),
      });
    }
    list.sort((a, b) => a.firstCreatedAt - b.firstCreatedAt || a.key.localeCompare(b.key));
    if (list.length > 0) out.set(msgId, list);
  }
  return out;
}

/** Accessible reactor summary label/tooltip (e.g. `👍 reacted by You and worker1 (2)`). */
export function formatReactorLabel(summary: ReactionSummary, selfId: string): string {
  const glyph = summary.kind === 'custom' ? (summary.label || defaultCustomShortcode(summary.key)) : summary.key;
  const names: string[] = [];
  if (summary.viewerReacted) names.push('You');
  for (const a of summary.actors) {
    if (isViewerActor(a, selfId)) continue;
    names.push(normalizePrincipal(a, selfId).id);
  }
  let who: string;
  if (names.length === 0) who = 'someone';
  else if (names.length === 1) who = names[0]!;
  else if (names.length === 2) who = `${names[0]} and ${names[1]}`;
  else if (names.length === 3) who = `${names[0]}, ${names[1]}, and ${names[2]}`;
  else who = `${names[0]}, ${names[1]}, and ${names.length - 2} others`;
  const suffix = summary.count > 1 ? ` (${summary.count})` : '';
  return `${glyph} reacted by ${who}${suffix}`;
}
