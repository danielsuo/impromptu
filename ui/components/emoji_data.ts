export interface EmojiCategoryDef {
  id: string;
  icon: string;
  label: string;
}

export interface EmojiCatalogEntry {
  emoji: string;
  shortcode: string;
  name: string;
  keywords: string;
  category: string;
}

const CMP_EMOJI_RECENT_KEY = 'imp_composer_recent_emojis_v1';
const CMP_EMOJI_DEFAULT_RECENT = ['👍', '🚀', '🎉', '❤️', '🔥', '👀', '✅', '💡'];

export const CMP_EMOJI_CATEGORIES: EmojiCategoryDef[] = [
  { id: 'recent', icon: '🕒', label: 'Recent' },
  { id: 'smileys', icon: '😀', label: 'Smileys & People' },
  { id: 'gestures', icon: '👍', label: 'Gestures & Reactions' },
  { id: 'nature', icon: '🌿', label: 'Animals & Nature' },
  { id: 'food', icon: '🍕', label: 'Food & Drink' },
  { id: 'objects', icon: '🚀', label: 'Work & Objects' },
  { id: 'symbols', icon: '✅', label: 'Symbols & Status' },
  { id: 'travel', icon: '✈️', label: 'Travel & Places' },
  { id: 'flags', icon: '🏁', label: 'Flags' },
];

type EmojiSeedTuple = [string, string, string, string, string];

const CMP_EMOJI_SEED: EmojiSeedTuple[] = [
  // Smileys & People
  ['😀', 'grinning', 'Grinning Face', 'happy smile', 'smileys'],
  ['😃', 'smiley', 'Grinning Face with Big Eyes', 'happy smile joy', 'smileys'],
  ['😄', 'smile', 'Grinning Face with Smiling Eyes', 'happy laugh', 'smileys'],
  ['😁', 'grin', 'Beaming Face', 'smile happy', 'smileys'],
  ['😆', 'laughing', 'Grinning Squinting Face', 'lol haha satisfied', 'smileys'],
  ['😅', 'sweat_smile', 'Grinning Face with Sweat', 'relief phew nervous', 'smileys'],
  ['🤣', 'rofl', 'Rolling on the Floor Laughing', 'lol lmao hilarious', 'smileys'],
  ['😂', 'joy', 'Face with Tears of Joy', 'lol funny laugh cry', 'smileys'],
  ['🙂', 'slightly_smiling_face', 'Slightly Smiling Face', 'smile ok', 'smileys'],
  ['🙃', 'upside_down_face', 'Upside-Down Face', 'sarcasm silly', 'smileys'],
  ['😉', 'wink', 'Winking Face', 'flirt playful', 'smileys'],
  ['😊', 'blush', 'Smiling Face with Smiling Eyes', 'happy warm thanks', 'smileys'],
  ['😇', 'innocent', 'Smiling Face with Halo', 'angel good', 'smileys'],
  ['🥰', 'smiling_face_with_hearts', 'Smiling Face with Hearts', 'love adore', 'smileys'],
  ['😍', 'heart_eyes', 'Smiling Face with Heart-Eyes', 'love crush', 'smileys'],
  ['🤩', 'star_struck', 'Star-Struck', 'wow amazing excited', 'smileys'],
  ['😘', 'kissing_heart', 'Face Blowing a Kiss', 'love kiss', 'smileys'],
  ['😋', 'yum', 'Face Savoring Food', 'delicious tasty', 'smileys'],
  ['😛', 'stuck_out_tongue', 'Face with Tongue', 'playful silly', 'smileys'],
  ['😜', 'stuck_out_tongue_winking_eye', 'Winking Face with Tongue', 'joke silly', 'smileys'],
  ['🤪', 'zany_face', 'Zany Face', 'crazy wild goofy', 'smileys'],
  ['🤨', 'raised_eyebrow', 'Face with Raised Eyebrow', 'skeptical hmm suspect', 'smileys'],
  ['🧐', 'monocle_face', 'Face with Monocle', 'inspect investigate review', 'smileys'],
  ['🤓', 'nerd_face', 'Nerd Face', 'geek smart code', 'smileys'],
  ['😎', 'sunglasses', 'Smiling Face with Sunglasses', 'cool chill awesome', 'smileys'],
  ['🥳', 'partying_face', 'Partying Face', 'party celebrate birthday', 'smileys'],
  ['😏', 'smirk', 'Smirking Face', 'smug sly', 'smileys'],
  ['😒', 'unamused', 'Unamused Face', 'meh annoyed', 'smileys'],
  ['😞', 'disappointed', 'Disappointed Face', 'sad', 'smileys'],
  ['😔', 'pensive', 'Pensive Face', 'sad thoughtful', 'smileys'],
  ['😟', 'worried', 'Worried Face', 'concern anxious', 'smileys'],
  ['😕', 'confused', 'Confused Face', 'puzzled unsure', 'smileys'],
  ['🙁', 'slightly_frowning_face', 'Slightly Frowning Face', 'sad frown', 'smileys'],
  ['😣', 'persevere', 'Persevering Face', 'struggle', 'smileys'],
  ['😖', 'confounded', 'Confounded Face', 'frustrated', 'smileys'],
  ['😫', 'tired_face', 'Tired Face', 'exhausted', 'smileys'],
  ['😩', 'weary', 'Weary Face', 'tired', 'smileys'],
  ['🥺', 'pleading_face', 'Pleading Face', 'please puppy eyes', 'smileys'],
  ['😢', 'cry', 'Crying Face', 'sad tear', 'smileys'],
  ['😭', 'sob', 'Loudly Crying Face', 'sad cry tears', 'smileys'],
  ['😤', 'triumph', 'Face with Steam From Nose', 'proud huff', 'smileys'],
  ['😠', 'angry', 'Angry Face', 'mad upset', 'smileys'],
  ['😡', 'rage', 'Enraged Face', 'furious mad', 'smileys'],
  ['🤯', 'exploding_head', 'Exploding Head', 'mindblown shocked', 'smileys'],
  ['😳', 'flushed', 'Flushed Face', 'embarrassed surprised', 'smileys'],
  ['🥵', 'hot_face', 'Hot Face', 'heat sweat', 'smileys'],
  ['🥶', 'cold_face', 'Cold Face', 'freezing chill', 'smileys'],
  ['😱', 'scream', 'Face Screaming in Fear', 'shocked omg', 'smileys'],
  ['😨', 'fearful', 'Fearful Face', 'scared', 'smileys'],
  ['😰', 'cold_sweat', 'Anxious Face with Sweat', 'nervous', 'smileys'],
  ['😥', 'disappointed_relieved', 'Sad but Relieved Face', 'whew', 'smileys'],
  ['🤗', 'hugging_face', 'Smiling Face with Open Hands', 'hug welcome', 'smileys'],
  ['🤔', 'thinking', 'Thinking Face', 'hmm ponder question', 'smileys'],
  ['🤭', 'hand_over_mouth', 'Face with Hand Over Mouth', 'oops giggle', 'smileys'],
  ['🤫', 'shushing_face', 'Shushing Face', 'quiet secret shh', 'smileys'],
  ['🤥', 'lying_face', 'Lying Face', 'pinocchio', 'smileys'],
  ['😶', 'no_mouth', 'Face Without Mouth', 'speechless silent', 'smileys'],
  ['😐', 'neutral_face', 'Neutral Face', 'meh blank', 'smileys'],
  ['😑', 'expressionless', 'Expressionless Face', 'deadpan', 'smileys'],
  ['😬', 'grimacing', 'Grimacing Face', 'awkward yikes', 'smileys'],
  ['🙄', 'rolling_eyes', 'Face with Rolling Eyes', 'eyeroll whatever', 'smileys'],
  ['😯', 'hushed', 'Hushed Face', 'surprised', 'smileys'],
  ['😮', 'open_mouth', 'Face with Open Mouth', 'wow surprised', 'smileys'],
  ['😲', 'astonished', 'Astonished Face', 'amazed shocked', 'smileys'],
  ['🥱', 'yawning_face', 'Yawning Face', 'sleepy bored', 'smileys'],
  ['😴', 'sleeping', 'Sleeping Face', 'zzz sleep nap', 'smileys'],
  ['🤤', 'drooling_face', 'Drooling Face', 'yum want', 'smileys'],
  ['😪', 'sleepy', 'Sleepy Face', 'tired', 'smileys'],
  ['😵', 'dizzy_face', 'Face with Crossed-Out Eyes', 'dizzy stunned', 'smileys'],
  ['🤐', 'zipper_mouth_face', 'Zipper-Mouth Face', 'sealed quiet', 'smileys'],
  ['🥴', 'woozy_face', 'Woozy Face', 'dizzy', 'smileys'],
  ['🤢', 'nauseated_face', 'Nauseated Face', 'sick', 'smileys'],
  ['🤧', 'sneezing_face', 'Sneezing Face', 'achoo sick', 'smileys'],
  ['😷', 'mask', 'Face with Medical Mask', 'sick mask', 'smileys'],
  ['🤒', 'face_with_thermometer', 'Face with Thermometer', 'fever sick', 'smileys'],
  ['🤠', 'cowboy_hat_face', 'Cowboy Hat Face', 'yeehaw western', 'smileys'],
  ['🥸', 'disguised_face', 'Disguised Face', 'incognito', 'smileys'],
  ['🫠', 'melting_face', 'Melting Face', 'melt embarrassed', 'smileys'],
  ['🫡', 'saluting_face', 'Saluting Face', 'salute aye sir', 'smileys'],
  ['🫡', 'salute', 'Saluting Face', 'respect aye', 'smileys'],
  ['👻', 'ghost', 'Ghost', 'spooky boo', 'smileys'],
  ['👽', 'alien', 'Extraterrestrial Alien', 'ufo space', 'smileys'],
  ['🤖', 'robot', 'Robot', 'bot ai agent automation', 'smileys'],
  ['👾', 'space_invader', 'Alien Monster', 'game retro', 'smileys'],
  ['💀', 'skull', 'Skull', 'dead rip', 'smileys'],
  ['💩', 'poop', 'Pile of Poo', 'hankey', 'smileys'],
  ['🤡', 'clown_face', 'Clown Face', 'silly circus', 'smileys'],
  ['👤', 'bust_in_silhouette', 'Bust in Silhouette', 'user person profile', 'smileys'],
  ['👥', 'busts_in_silhouette', 'Busts in Silhouette', 'team group users', 'smileys'],
  ['🧠', 'brain', 'Brain', 'smart think mind ai', 'smileys'],
  ['👀', 'eyes', 'Eyes', 'look see watch review', 'smileys'],
  ['👁️', 'eye', 'Eye', 'watch observe', 'smileys'],

  // Gestures & Reactions
  ['👍', 'thumbsup', 'Thumbs Up', '+1 approve ok yes lgtm like', 'gestures'],
  ['👍', '+1', 'Thumbs Up', 'thumbsup approve ok yes lgtm', 'gestures'],
  ['👎', 'thumbsdown', 'Thumbs Down', '-1 disapprove no reject', 'gestures'],
  ['👎', '-1', 'Thumbs Down', 'thumbsdown no reject', 'gestures'],
  ['👏', 'clap', 'Clapping Hands', 'applause bravo congrats', 'gestures'],
  ['🙌', 'raised_hands', 'Raising Hands', 'hooray celebrate yay', 'gestures'],
  ['🫶', 'heart_hands', 'Heart Hands', 'love care', 'gestures'],
  ['🤝', 'handshake', 'Handshake', 'deal agree partner', 'gestures'],
  ['🙏', 'pray', 'Folded Hands', 'please thanks hope highfive', 'gestures'],
  ['💪', 'muscle', 'Flexed Biceps', 'strong power work', 'gestures'],
  ['👋', 'wave', 'Waving Hand', 'hello hi bye', 'gestures'],
  ['✋', 'raised_hand', 'Raised Hand', 'stop wait highfive', 'gestures'],
  ['👌', 'ok_hand', 'OK Hand', 'perfect good nice', 'gestures'],
  ['🤌', 'pinched_fingers', 'Pinched Fingers', 'chef kiss', 'gestures'],
  ['✌️', 'v', 'Victory Hand', 'peace two', 'gestures'],
  ['🤞', 'crossed_fingers', 'Crossed Fingers', 'luck hope', 'gestures'],
  ['🤟', 'love_you_gesture', 'Love-You Gesture', 'rock', 'gestures'],
  ['🤘', 'metal', 'Sign of the Horns', 'rock', 'gestures'],
  ['🤙', 'call_me_hand', 'Call Me Hand', 'shaka hang loose', 'gestures'],
  ['👈', 'point_left', 'Backhand Index Pointing Left', 'left', 'gestures'],
  ['👉', 'point_right', 'Backhand Index Pointing Right', 'right next', 'gestures'],
  ['👆', 'point_up_2', 'Backhand Index Pointing Up', 'up above', 'gestures'],
  ['👇', 'point_down', 'Backhand Index Pointing Down', 'down below', 'gestures'],
  ['☝️', 'point_up', 'Index Pointing Up', 'one note', 'gestures'],
  ['✍️', 'writing_hand', 'Writing Hand', 'write edit draft', 'gestures'],
  ['🫡', 'saluting', 'Saluting Face', 'aye respect', 'gestures'],
  ['🎉', 'tada', 'Party Popper', 'celebrate party hooray congrats', 'gestures'],
  ['🎊', 'confetti_ball', 'Confetti Ball', 'celebrate party', 'gestures'],
  ['🥳', 'party', 'Partying Face', 'celebrate', 'gestures'],
  ['💯', '100', 'Hundred Points', 'perfect score full', 'gestures'],
  ['🔥', 'fire', 'Fire', 'lit hot flame', 'gestures'],
  ['✨', 'sparkles', 'Sparkles', 'magic clean new shine', 'gestures'],
  ['🌟', 'star2', 'Glowing Star', 'bright awesome', 'gestures'],
  ['⭐', 'star', 'Star', 'favorite rating', 'gestures'],
  ['💥', 'boom', 'Collision', 'crash bang explode', 'gestures'],
  ['❤️', 'heart', 'Red Heart', 'love like', 'gestures'],
  ['🧡', 'orange_heart', 'Orange Heart', 'love', 'gestures'],
  ['💛', 'yellow_heart', 'Yellow Heart', 'love', 'gestures'],
  ['💚', 'green_heart', 'Green Heart', 'love', 'gestures'],
  ['💙', 'blue_heart', 'Blue Heart', 'love', 'gestures'],
  ['💜', 'purple_heart', 'Purple Heart', 'love', 'gestures'],
  ['🖤', 'black_heart', 'Black Heart', 'love', 'gestures'],
  ['🤍', 'white_heart', 'White Heart', 'love', 'gestures'],
  ['💔', 'broken_heart', 'Broken Heart', 'sad', 'gestures'],
  ['🏆', 'trophy', 'Trophy', 'win award champion', 'gestures'],
  ['🥇', 'first_place_medal', '1st Place Medal', 'gold winner', 'gestures'],

  // Animals & Nature
  ['🐶', 'dog', 'Dog Face', 'puppy pet', 'nature'],
  ['🐱', 'cat', 'Cat Face', 'kitty pet', 'nature'],
  ['🐭', 'mouse', 'Mouse Face', 'pet', 'nature'],
  ['🐹', 'hamster', 'Hamster', 'pet', 'nature'],
  ['🐰', 'rabbit', 'Rabbit Face', 'bunny', 'nature'],
  ['🦊', 'fox_face', 'Fox', 'clever', 'nature'],
  ['🐻', 'bear', 'Bear', 'animal', 'nature'],
  ['🐼', 'panda_face', 'Panda', 'bear', 'nature'],
  ['🐨', 'koala', 'Koala', 'animal', 'nature'],
  ['🐯', 'tiger', 'Tiger Face', 'cat', 'nature'],
  ['🦁', 'lion', 'Lion', 'king', 'nature'],
  ['🐸', 'frog', 'Frog', 'toad', 'nature'],
  ['🐵', 'monkey_face', 'Monkey Face', 'ape', 'nature'],
  ['🙈', 'see_no_evil', 'See-No-Evil Monkey', 'oops hide', 'nature'],
  ['🙉', 'hear_no_evil', 'Hear-No-Evil Monkey', 'ignore', 'nature'],
  ['🙊', 'speak_no_evil', 'Speak-No-Evil Monkey', 'oops secret', 'nature'],
  ['🐔', 'chicken', 'Chicken', 'bird', 'nature'],
  ['🐧', 'penguin', 'Penguin', 'linux bird', 'nature'],
  ['🐦', 'bird', 'Bird', 'tweet', 'nature'],
  ['🦅', 'eagle', 'Eagle', 'bird', 'nature'],
  ['🦉', 'owl', 'Owl', 'wise night', 'nature'],
  ['🦆', 'duck', 'Duck', 'rubber duck debug', 'nature'],
  ['🦄', 'unicorn', 'Unicorn', 'magic startup', 'nature'],
  ['🐝', 'bee', 'Honeybee', 'buzz insect', 'nature'],
  ['🐛', 'bug', 'Bug', 'insect defect issue', 'nature'],
  ['🦋', 'butterfly', 'Butterfly', 'transform', 'nature'],
  ['🐌', 'snail', 'Snail', 'slow', 'nature'],
  ['🐢', 'turtle', 'Turtle', 'slow steady', 'nature'],
  ['🐙', 'octopus', 'Octopus', 'tentacle', 'nature'],
  ['🦀', 'crab', 'Crab', 'rustacean ferris rust', 'nature'],
  ['🐳', 'whale', 'Spouting Whale', 'docker ocean', 'nature'],
  ['🐬', 'dolphin', 'Dolphin', 'ocean', 'nature'],
  ['🦈', 'shark', 'Shark', 'ocean', 'nature'],
  ['🌿', 'herb', 'Herb', 'leaf plant green', 'nature'],
  ['🌱', 'seedling', 'Seedling', 'sprout grow new', 'nature'],
  ['🌲', 'evergreen_tree', 'Evergreen Tree', 'pine forest', 'nature'],
  ['🌳', 'deciduous_tree', 'Deciduous Tree', 'tree nature', 'nature'],
  ['🌸', 'cherry_blossom', 'Cherry Blossom', 'flower spring', 'nature'],
  ['🌻', 'sunflower', 'Sunflower', 'flower sun', 'nature'],
  ['🍀', 'four_leaf_clover', 'Four Leaf Clover', 'luck', 'nature'],
  ['☀️', 'sunny', 'Sun', 'bright weather day', 'nature'],
  ['🌙', 'crescent_moon', 'Crescent Moon', 'night sleep', 'nature'],
  ['🌈', 'rainbow', 'Rainbow', 'colors', 'nature'],
  ['⚡', 'zap', 'High Voltage', 'lightning fast energy power', 'nature'],
  ['❄️', 'snowflake', 'Snowflake', 'cold winter freeze', 'nature'],
  ['💧', 'droplet', 'Droplet', 'water sweat', 'nature'],
  ['🌊', 'ocean', 'Water Wave', 'sea wave', 'nature'],

  // Food & Drink
  ['🍎', 'apple', 'Red Apple', 'fruit', 'food'],
  ['🍊', 'tangerine', 'Tangerine', 'orange fruit', 'food'],
  ['🍋', 'lemon', 'Lemon', 'citrus sour', 'food'],
  ['🍌', 'banana', 'Banana', 'fruit', 'food'],
  ['🍉', 'watermelon', 'Watermelon', 'fruit summer', 'food'],
  ['🍇', 'grapes', 'Grapes', 'fruit', 'food'],
  ['🍓', 'strawberry', 'Strawberry', 'berry fruit', 'food'],
  ['🥑', 'avocado', 'Avocado', 'toast guac', 'food'],
  ['🍅', 'tomato', 'Tomato', 'veggie', 'food'],
  ['🥕', 'carrot', 'Carrot', 'veggie', 'food'],
  ['🌽', 'corn', 'Ear of Corn', 'maize', 'food'],
  ['🍞', 'bread', 'Bread', 'toast', 'food'],
  ['🥐', 'croissant', 'Croissant', 'pastry breakfast', 'food'],
  ['🧀', 'cheese', 'Cheese Wedge', 'swiss', 'food'],
  ['🍔', 'hamburger', 'Hamburger', 'burger lunch', 'food'],
  ['🍟', 'fries', 'French Fries', 'snack', 'food'],
  ['🍕', 'pizza', 'Pizza', 'slice lunch', 'food'],
  ['🌮', 'taco', 'Taco', 'mexican', 'food'],
  ['🌯', 'burrito', 'Burrito', 'wrap', 'food'],
  ['🍜', 'ramen', 'Steaming Bowl', 'noodles soup', 'food'],
  ['🍣', 'sushi', 'Sushi', 'japanese', 'food'],
  ['🥟', 'dumpling', 'Dumpling', 'dimsum', 'food'],
  ['🍩', 'doughnut', 'Doughnut', 'donut sweet', 'food'],
  ['🍪', 'cookie', 'Cookie', 'sweet biscuit', 'food'],
  ['🎂', 'birthday', 'Birthday Cake', 'celebrate', 'food'],
  ['🍰', 'cake', 'Shortcake', 'dessert', 'food'],
  ['🍫', 'chocolate_bar', 'Chocolate Bar', 'candy sweet', 'food'],
  ['🍿', 'popcorn', 'Popcorn', 'movie snack', 'food'],
  ['☕', 'coffee', 'Hot Beverage', 'tea espresso cafe', 'food'],
  ['🍵', 'tea', 'Teacup Without Handle', 'matcha green tea', 'food'],
  ['🧋', 'bubble_tea', 'Bubble Tea', 'boba', 'food'],
  ['🍺', 'beer', 'Beer Mug', 'cheers drink', 'food'],
  ['🍻', 'beers', 'Clinking Beer Mugs', 'cheers celebrate', 'food'],
  ['🥂', 'champagne_glass', 'Clinking Glasses', 'toast cheers', 'food'],
  ['🍷', 'wine_glass', 'Wine Glass', 'drink', 'food'],

  // Work & Objects
  ['🚀', 'rocket', 'Rocket', 'launch ship deploy space fast', 'objects'],
  ['💻', 'computer', 'Laptop', 'code dev mac pc', 'objects'],
  ['🖥️', 'desktop_computer', 'Desktop Computer', 'monitor screen', 'objects'],
  ['⌨️', 'keyboard', 'Keyboard', 'type code', 'objects'],
  ['🖱️', 'computer_mouse', 'Computer Mouse', 'click', 'objects'],
  ['📱', 'iphone', 'Mobile Phone', 'cell smartphone', 'objects'],
  ['🔋', 'battery', 'Battery', 'power charge', 'objects'],
  ['🔌', 'electric_plug', 'Electric Plug', 'power connect', 'objects'],
  ['💡', 'bulb', 'Light Bulb', 'idea insight tip', 'objects'],
  ['🔦', 'flashlight', 'Flashlight', 'search light', 'objects'],
  ['🔧', 'wrench', 'Wrench', 'fix tool config', 'objects'],
  ['🔨', 'hammer', 'Hammer', 'build fix', 'objects'],
  ['🛠️', 'hammer_and_wrench', 'Hammer and Wrench', 'tools repair build', 'objects'],
  ['⚙️', 'gear', 'Gear', 'settings config options', 'objects'],
  ['🧪', 'test_tube', 'Test Tube', 'test experiment lab', 'objects'],
  ['🔬', 'microscope', 'Microscope', 'debug inspect research', 'objects'],
  ['🔭', 'telescope', 'Telescope', 'explore search', 'objects'],
  ['📡', 'satellite', 'Satellite Antenna', 'signal broadcast', 'objects'],
  ['📦', 'package', 'Package', 'crate build release ship', 'objects'],
  ['📫', 'mailbox', 'Closed Mailbox with Raised Flag', 'mail inbox', 'objects'],
  ['📝', 'memo', 'Memo', 'note edit write doc', 'objects'],
  ['📋', 'clipboard', 'Clipboard', 'tasks checklist paste', 'objects'],
  ['📄', 'page_facing_up', 'Page Facing Up', 'file document', 'objects'],
  ['📁', 'file_folder', 'File Folder', 'directory', 'objects'],
  ['📂', 'open_file_folder', 'Open File Folder', 'directory', 'objects'],
  ['📅', 'date', 'Calendar', 'schedule event', 'objects'],
  ['📌', 'pushpin', 'Pushpin', 'pin important', 'objects'],
  ['📍', 'round_pushpin', 'Round Pushpin', 'location pin', 'objects'],
  ['📎', 'paperclip', 'Paperclip', 'attach file', 'objects'],
  ['🔗', 'link', 'Link', 'url chain connect', 'objects'],
  ['🔍', 'mag', 'Magnifying Glass Tilted Left', 'search find lookup', 'objects'],
  ['🔐', 'closed_lock_with_key', 'Locked with Key', 'security auth', 'objects'],
  ['🔒', 'lock', 'Locked', 'security private', 'objects'],
  ['🔓', 'unlock', 'Unlocked', 'open access', 'objects'],
  ['🔑', 'key', 'Key', 'secret auth password', 'objects'],
  ['🔔', 'bell', 'Bell', 'notify alert ping', 'objects'],
  ['🔕', 'no_bell', 'Bell with Slash', 'mute quiet', 'objects'],
  ['📣', 'mega', 'Megaphone', 'announce broadcast', 'objects'],
  ['💬', 'speech_balloon', 'Speech Balloon', 'comment chat message', 'objects'],
  ['💭', 'thought_balloon', 'Thought Balloon', 'idea think', 'objects'],
  ['🎯', 'dart', 'Bullseye', 'target goal focus', 'objects'],
  ['🧩', 'jigsaw', 'Puzzle Piece', 'plugin extension module', 'objects'],
  ['🎮', 'video_game', 'Video Game', 'play controller', 'objects'],
  ['🎨', 'art', 'Artist Palette', 'design ui style color', 'objects'],
  ['📚', 'books', 'Books', 'docs library read', 'objects'],
  ['🏷️', 'label', 'Label', 'tag category', 'objects'],
  ['🗑️', 'wastebasket', 'Wastebasket', 'delete trash remove', 'objects'],
  ['⏳', 'hourglass_flowing_sand', 'Hourglass Not Done', 'wait pending loading', 'objects'],
  ['⏱️', 'stopwatch', 'Stopwatch', 'latency perf timer', 'objects'],
  ['📊', 'bar_chart', 'Bar Chart', 'metrics stats graph', 'objects'],
  ['📈', 'chart_with_upwards_trend', 'Chart Increasing', 'growth metrics', 'objects'],
  ['📉', 'chart_with_downwards_trend', 'Chart Decreasing', 'drop metrics', 'objects'],

  // Symbols & Status
  ['✅', 'white_check_mark', 'Check Mark Button', 'check done pass ok yes', 'symbols'],
  ['☑️', 'ballot_box_with_check', 'Check Box with Check', 'check task', 'symbols'],
  ['✔️', 'heavy_check_mark', 'Check Mark', 'done ok', 'symbols'],
  ['❌', 'x', 'Cross Mark', 'error fail no cancel close', 'symbols'],
  ['❎', 'negative_squared_cross_mark', 'Cross Mark Button', 'no cancel', 'symbols'],
  ['⚠️', 'warning', 'Warning', 'alert caution warn', 'symbols'],
  ['🚨', 'rotating_light', 'Police Car Light', 'alert emergency incident pager', 'symbols'],
  ['🛑', 'stop_sign', 'Stop Sign', 'halt block', 'symbols'],
  ['⛔', 'no_entry', 'No Entry', 'blocked forbid', 'symbols'],
  ['🚫', 'no_entry_sign', 'Prohibited', 'ban disallow', 'symbols'],
  ['❓', 'question', 'Red Question Mark', 'help ask unknown', 'symbols'],
  ['❗', 'exclamation', 'Red Exclamation Mark', 'important alert', 'symbols'],
  ['ℹ️', 'information_source', 'Information', 'info help details', 'symbols'],
  ['🆕', 'new', 'NEW Button', 'fresh', 'symbols'],
  ['🆙', 'up', 'UP! Button', 'upgrade', 'symbols'],
  ['🆗', 'ok', 'OK Button', 'good', 'symbols'],
  ['🔴', 'red_circle', 'Red Circle', 'fail offline critical', 'symbols'],
  ['🟠', 'orange_circle', 'Orange Circle', 'warn amber', 'symbols'],
  ['🟡', 'yellow_circle', 'Yellow Circle', 'pending warn', 'symbols'],
  ['🟢', 'green_circle', 'Green Circle', 'online pass ok healthy', 'symbols'],
  ['🔵', 'blue_circle', 'Blue Circle', 'info active', 'symbols'],
  ['🟣', 'purple_circle', 'Purple Circle', 'dot', 'symbols'],
  ['⚪', 'white_circle', 'White Circle', 'dot', 'symbols'],
  ['⚫', 'black_circle', 'Black Circle', 'dot', 'symbols'],
  ['🔄', 'arrows_counterclockwise', 'Counterclockwise Arrows Button', 'refresh sync reload', 'symbols'],
  ['♻️', 'recycle', 'Recycling Symbol', 'reuse clean', 'symbols'],
  ['➕', 'heavy_plus_sign', 'Plus', 'add', 'symbols'],
  ['➖', 'heavy_minus_sign', 'Minus', 'remove', 'symbols'],
  ['➡️', 'arrow_right', 'Right Arrow', 'next forward', 'symbols'],
  ['⬅️', 'arrow_left', 'Left Arrow', 'back prev', 'symbols'],
  ['⬆️', 'arrow_up', 'Up Arrow', 'up', 'symbols'],
  ['⬇️', 'arrow_down', 'Down Arrow', 'down', 'symbols'],
  ['♾️', 'infinity', 'Infinity', 'forever loop', 'symbols'],
  ['©️', 'copyright', 'Copyright', 'c', 'symbols'],

  // Travel & Places
  ['✈️', 'airplane', 'Airplane', 'flight travel', 'travel'],
  ['🚗', 'car', 'Automobile', 'drive vehicle', 'travel'],
  ['🚕', 'taxi', 'Taxi', 'cab', 'travel'],
  ['🚌', 'bus', 'Bus', 'transit', 'travel'],
  ['🚆', 'train2', 'Train', 'rail transit', 'travel'],
  ['🚲', 'bike', 'Bicycle', 'cycle', 'travel'],
  ['🚢', 'ship', 'Ship', 'boat', 'travel'],
  ['🛸', 'flying_saucer', 'Flying Saucer', 'ufo alien', 'travel'],
  ['🏠', 'house', 'House', 'home', 'travel'],
  ['🏢', 'office', 'Office Building', 'work corp', 'travel'],
  ['🏗️', 'building_construction', 'Building Construction', 'wip infra', 'travel'],
  ['🗺️', 'world_map', 'World Map', 'geography', 'travel'],
  ['🌍', 'earth_africa', 'Globe Showing Europe-Africa', 'world global', 'travel'],
  ['🌎', 'earth_americas', 'Globe Showing Americas', 'world global', 'travel'],
  ['🌏', 'earth_asia', 'Globe Showing Asia-Australia', 'world global', 'travel'],
  ['🏔️', 'mountain_snow', 'Snow-Capped Mountain', 'peak', 'travel'],
  ['🏝️', 'desert_island', 'Desert Island', 'vacation', 'travel'],
  ['🏕️', 'camping', 'Camping', 'tent outdoors', 'travel'],

  // Flags
  ['🏁', 'checkered_flag', 'Chequered Flag', 'finish race done', 'flags'],
  ['🚩', 'triangular_flag', 'Triangular Flag', 'flag warn milestone', 'flags'],
  ['🏴', 'black_flag', 'Black Flag', 'flag', 'flags'],
  ['🏳️', 'white_flag', 'White Flag', 'surrender', 'flags'],
  ['🏳️‍🌈', 'rainbow_flag', 'Rainbow Flag', 'pride', 'flags'],
  ['🇺🇸', 'us', 'Flag: United States', 'usa america', 'flags'],
  ['🇬🇧', 'gb', 'Flag: United Kingdom', 'uk britain', 'flags'],
  ['🇨🇦', 'ca', 'Flag: Canada', 'canada', 'flags'],
  ['🇩🇪', 'de', 'Flag: Germany', 'germany', 'flags'],
  ['🇫🇷', 'fr', 'Flag: France', 'france', 'flags'],
  ['🇯🇵', 'jp', 'Flag: Japan', 'japan', 'flags'],
  ['🇰🇷', 'kr', 'Flag: South Korea', 'korea', 'flags'],
  ['🇮🇳', 'in', 'Flag: India', 'india', 'flags'],
  ['🇧🇷', 'br', 'Flag: Brazil', 'brazil', 'flags'],
  ['🇦🇺', 'au', 'Flag: Australia', 'australia', 'flags'],
];

export const CMP_EMOJI_CATALOG: EmojiCatalogEntry[] = (() => {
  const seen = new Set<string>();
  const out: EmojiCatalogEntry[] = [];
  for (const [emoji, shortcode, name, keywords, category] of CMP_EMOJI_SEED) {
    const key = `${emoji}|${shortcode}`;
    if (seen.has(key)) continue;
    seen.add(key);
    out.push({ emoji, shortcode, name, keywords, category });
  }
  return out;
})();

const CMP_EMOJI_BY_CHAR = new Map<string, EmojiCatalogEntry>();
const CMP_EMOJI_BY_SHORTCODE = new Map<string, EmojiCatalogEntry>();
for (const entry of CMP_EMOJI_CATALOG) {
  if (!CMP_EMOJI_BY_CHAR.has(entry.emoji)) CMP_EMOJI_BY_CHAR.set(entry.emoji, entry);
  CMP_EMOJI_BY_SHORTCODE.set(entry.shortcode.toLowerCase(), entry);
}

/**
 * Read recently used emojis from localStorage (falling back to defaults).
 * @return {!Array<string>} List of recent emoji characters.
 */
export function cmpGetRecentEmojis(): string[] {
  try {
    if (typeof localStorage !== 'undefined') {
      const raw = localStorage.getItem(CMP_EMOJI_RECENT_KEY);
      if (raw) {
        const parsed = JSON.parse(raw);
        if (Array.isArray(parsed)) {
          const valid = parsed.filter((x): x is string => typeof x === 'string' && x.length > 0);
          if (valid.length) return valid.slice(0, 16);
        }
      }
    }
  } catch {
    // Ignore storage access errors in sandboxed/private contexts.
  }
  return CMP_EMOJI_DEFAULT_RECENT.slice();
}

/**
 * Record a selected emoji at the front of the Recent list in localStorage.
 * @param {string} emoji Emoji character to record.
 * @return {!Array<string>} Updated recent emoji list.
 */
export function cmpRecordRecentEmoji(emoji: string): string[] {
  const clean = String(emoji || '').trim();
  if (!clean) return cmpGetRecentEmojis();
  const prev = cmpGetRecentEmojis().filter((e) => e !== clean);
  const next = [clean, ...prev].slice(0, 16);
  try {
    if (typeof localStorage !== 'undefined') {
      localStorage.setItem(CMP_EMOJI_RECENT_KEY, JSON.stringify(next));
    }
  } catch {
    // Ignore storage write errors.
  }
  return next;
}

/**
 * Look up an emoji entry by Unicode character.
 * @param {string} ch Unicode emoji character.
 * @return {?Object} Matching catalog entry or undefined.
 */
export function cmpEmojiEntryByChar(ch: string): EmojiCatalogEntry | undefined {
  return CMP_EMOJI_BY_CHAR.get(ch);
}

/**
 * Look up an emoji entry by exact shortcode (case-insensitive, without colons).
 * @param {string} shortcode Emoji shortcode name.
 * @return {?Object} Matching catalog entry or undefined.
 */
export function cmpFindEmojiByShortcode(shortcode: string): EmojiCatalogEntry | undefined {
  return CMP_EMOJI_BY_SHORTCODE.get(String(shortcode || '').trim().toLowerCase());
}

/**
 * Search and rank emoji entries by shortcode, name, or keywords.
 * @param {string} query Search query string.
 * @param {string=} category Optional category filter.
 * @return {!Array<!Object>} Ranked matching emoji entries.
 */
export function cmpSearchEmojis(query: string, category?: string): EmojiCatalogEntry[] {
  const q = String(query || '').trim().toLowerCase().replace(/^:+|:+$/g, '');
  const cat = category && category !== 'all' && category !== 'recent' ? category : '';
  const pool = cat ? CMP_EMOJI_CATALOG.filter((e) => e.category === cat) : CMP_EMOJI_CATALOG;
  if (!q) return pool;

  const scored: Array<{ entry: EmojiCatalogEntry; score: number; idx: number }> = [];
  for (let i = 0; i < pool.length; i++) {
    const e = pool[i];
    const sc = e.shortcode.toLowerCase();
    const nm = e.name.toLowerCase();
    const kw = e.keywords.toLowerCase();
    let score = -1;
    if (sc === q) score = 200;
    else if (sc.startsWith(q)) score = 140;
    else if (nm.startsWith(q)) score = 110;
    else if (kw.split(/\s+/).some((w) => w.startsWith(q))) score = 90;
    else if (sc.includes(q)) score = 70;
    else if (nm.includes(q) || kw.includes(q)) score = 40;
    if (score >= 0) scored.push({ entry: e, score, idx: i });
  }
  scored.sort((a, b) => b.score - a.score || a.idx - b.idx);
  // Deduplicate identical emojis when searching unless distinct shortcodes matter.
  const seenChar = new Set<string>();
  const out: EmojiCatalogEntry[] = [];
  for (const s of scored) {
    if (seenChar.has(s.entry.emoji)) continue;
    seenChar.add(s.entry.emoji);
    out.push(s.entry);
  }
  return out;
}
