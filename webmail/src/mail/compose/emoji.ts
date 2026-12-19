// The emoji picker's list. 365's picker (strings "Emoji", "Emoji picker", "Insert emoji.", "Stickers") loads its
// catalogue from a chunk that is not part of the saved source, so this is a small Unicode set in 365's category
// order (documented in analysis/95-webmail.md §7.25).

export interface EmojiGroup {
  id: string;
  label: string;
  emoji: string[];
}

const split = (s: string): string[] => Array.from(new Intl.Segmenter('en', { granularity: 'grapheme' }).segment(s), (x) => x.segment).filter((x) => x.trim());

export const EMOJI_GROUPS: EmojiGroup[] = [
  { id: 'smileys', label: 'Smileys', emoji: split('😀😃😄😁😆😅😂🤣🙂😉😊😇🥰😍🤩😘😋😛😜🤪🤗🤔🤨😐😑😶🙄😏😴😌😎🤓😕😟🙁😮😲😳🥺😢😭😤😠😡🤯😱😨😰😓🤒🤕🥳') },
  { id: 'people', label: 'People', emoji: split('👍👎👌✌🤞👏🙌🙏🤝💪👋🤚✋👀👂👃🧠🫶🤷🙋🙆🙅💁🤦') },
  { id: 'animals', label: 'Animals & nature', emoji: split('🐶🐱🐭🐹🐰🦊🐻🐼🐨🐯🦁🐮🐷🐸🐵🐔🐧🐦🦆🦉🐝🦋🐢🐍🐙🐬🐳🌱🌲🌳🌴🌵🌸🌹🌻🌞🌙⭐🌈🔥💧') },
  { id: 'food', label: 'Food & drink', emoji: split('🍎🍊🍋🍌🍉🍇🍓🍒🍑🥑🍅🥕🌽🍞🧀🍕🍔🍟🌭🌮🍣🍩🍪🎂🍫🍿☕🍵🍺🍷🥂') },
  { id: 'activities', label: 'Activities & travel', emoji: split('⚽🏀🏈⚾🎾🏐🎯🎮🎲🎵🎸🎨🚗🚕🚌🚲✈🚀🚢🏠🏢🌍🗺⛰🏖') },
  { id: 'objects', label: 'Objects & symbols', emoji: split('💻📱📧📅📎📌📝📊💡🔒🔑⏰💰🎁🏆❤💙💚💛💜✅❌⚠❓❗💯🎉✨') },
];
