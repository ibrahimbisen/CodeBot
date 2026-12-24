function(kind, month, year, expected) {
  if (JSON.stringify([this.isConnected, location.origin, this.localName, this.type, this.id, this.name, this.getAttribute('autocomplete'), this.getAttribute('aria-label'), this.form?.action, this.form?.method]) !== expected || this.localName !== 'select' || this.multiple || this.disabled) throw new Error('The card field changed. Take a fresh snapshot.');
  const options = [...this.options];
  const usable = (option) => !option.disabled && option.parentElement?.disabled !== true;
  const clean = (text) => text.trim().toLowerCase().replace(/\.$/, '');
  const leadingNumber = (text) => { const match = /^0*([0-9]{1,2})(?![0-9])/.exec(text.trim()); return match ? Number(match[1]) : null; };
  const names = new Set();
  for (const locale of [document.documentElement.lang || undefined, 'en']) {
    for (const style of ['long', 'short']) {
      try { names.add(clean(new Intl.DateTimeFormat(locale, { month: style, timeZone: 'UTC' }).format(new Date(Date.UTC(2000, month - 1, 1))))); } catch {}
    }
  }
  const fullYear = String(year);
  const shortYear = fullYear.slice(-2);
  const rules = kind === 'year'
    ? [(o) => o.value.trim() === fullYear, (o) => o.text.trim() === fullYear, (o) => o.value.trim() === shortYear, (o) => o.text.trim() === shortYear]
    : [(o) => /^[0-9]{1,2}$/.test(o.value.trim()) && leadingNumber(o.value) === month, (o) => leadingNumber(o.text) === month, (o) => names.has(clean(o.text)) || names.has(clean(o.value))];
  for (const rule of rules) {
    const found = options.filter((option) => usable(option) && rule(option));
    if (found.length > 1) throw new Error('More than one ' + kind + ' option matches the card.');
    if (found.length === 1) {
      this.selectedIndex = found[0].index;
      this.dispatchEvent(new Event('input', { bubbles: true }));
      this.dispatchEvent(new Event('change', { bubbles: true }));
      return true;
    }
  }
  throw new Error('No ' + kind + ' option matches the card.');
}
