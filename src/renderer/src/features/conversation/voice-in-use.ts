let uses = 0;

export function markVoiceInUse(): () => void {
  let ended = false;
  const count = (change: number) => {
    uses += change;
    document.documentElement.toggleAttribute("data-voice-in-use", uses > 0);
  };
  count(1);
  return () => {
    if (ended) return;
    ended = true;
    count(-1);
  };
}
