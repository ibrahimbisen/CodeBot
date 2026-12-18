import { type AvatarHue, CHANNEL_ICON_NAMES, type ChannelIconName } from "@codebot/contracts/ipc";
import { AVATAR_HUE_CHOICES } from "@codebot/ui/bloub-avatar";

/** Words in a chat name that pick an icon. The first rule that matches wins. No AI, no network. */
const NAME_RULES: ReadonlyArray<readonly [RegExp, ChannelIconName]> = [
  [/\b(code|coding|dev|devs|engineering|bug|bugs|deploy|release|api|software|app)\b/i, "code"],
  [/\b(money|budget|finance|invoice|invoices|billing|payment|payments|sales|revenue|pricing)\b/i, "card"],
  [/\b(mail|email|emails|inbox|newsletter|outreach)\b/i, "mail"],
  [/\b(travel|trip|trips|holiday|vacation|flight|flights|world|global|web|website)\b/i, "globe"],
  [/\b(market|marketing|ads|ad|campaign|launch|promo|social|brand)\b/i, "megaphone"],
  [/\b(data|stats|report|reports|analytics|metrics|numbers|kpi)\b/i, "chart"],
  [/\b(support|help|helpdesk|customer|customers)\b/i, "lifebuoy"],
  [/\b(research|search|find|discovery)\b/i, "search"],
  [/\b(work|business|client|clients|job|jobs|team|office|hiring|hr)\b/i, "briefcase"],
  [/\b(plan|plans|schedule|calendar|meeting|meetings|event|events|roadmap)\b/i, "calendar"],
  [/\b(gift|gifts|party|birthday|wedding)\b/i, "gift"],
  [/\b(design|art|creative|logo|brand|draw)\b/i, "palette"],
  [/\b(idea|ideas|brain|brainstorm|think|strategy)\b/i, "brain"],
  [/\b(book|books|read|reading|study|learn|school|docs|notes|writing|blog)\b/i, "book"],
  [/\b(security|safe|legal|law|privacy|compliance)\b/i, "shield"],
  [/\b(shop|store|shopping|shop|market|retail|orders)\b/i, "store"],
  [/\b(flow|workflow|automation|pipeline|process)\b/i, "workflow"],
  [/\b(fast|quick|urgent|energy)\b/i, "zap"],
  [/\b(fun|magic|wow)\b/i, "sparkles"],
];

function stableHash(value: string): number {
  let hash = 0x811c9dc5;
  for (let index = 0; index < value.length; index += 1) {
    hash ^= value.charCodeAt(index);
    hash = Math.imul(hash, 0x01000193);
  }
  return hash >>> 0;
}

/** The icon and color a chat shows until somebody picks one. It is a pure function of the id and the name. */
export function defaultChannelIcon(id: string, name: string): { name: ChannelIconName; hue: AvatarHue } {
  const byName = NAME_RULES.find(([pattern]) => pattern.test(name))?.[1];
  const iconName = byName ?? CHANNEL_ICON_NAMES[stableHash(`icon:${id}`) % CHANNEL_ICON_NAMES.length] ?? "star";
  const choice = AVATAR_HUE_CHOICES[stableHash(`hue:${id}`) % AVATAR_HUE_CHOICES.length];
  return { name: iconName, hue: choice?.hue ?? 215 };
}
