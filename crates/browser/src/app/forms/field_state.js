function(expected, origin, select, text, requireActive) {
  if (!this.isConnected || this.ownerDocument !== document || window !== window.top || location.origin !== origin) return null;
  if (this.localName !== 'textarea' && (this.localName !== 'input' || !['text', 'search', 'tel', 'url', 'email'].includes(this.type))) return null;
  if (this.isContentEditable || this.readOnly || this.disabled || this.matches(':disabled') || this.getAttribute('aria-disabled') === 'true') return null;
  const autocomplete = (this.getAttribute('autocomplete') || this.form?.getAttribute('autocomplete') || '').toLowerCase().split(/\s+/);
  if (autocomplete.some(value => value.includes('password') || value === 'one-time-code' || value.startsWith('cc-'))) return null;
  if (this.getClientRects().length === 0) return null;
  for (let element = this; element; element = element.parentElement || element.getRootNode()?.host) {
    const style = getComputedStyle(element);
    if (Element.prototype.hasAttribute.call(element, 'hidden') || Element.prototype.hasAttribute.call(element, 'inert') || element.getAttribute('aria-hidden') === 'true' || style.display === 'none' || style.visibility === 'hidden' || style.visibility === 'collapse' || style.contentVisibility === 'hidden' || style.opacity === '0') return null;
  }
  const fingerprint = JSON.stringify([this.localName, this.type || '', this.getAttribute('autocomplete'), this.form?.getAttribute('autocomplete'), this.getAttribute('id'), this.getAttribute('name'), this.getAttribute('aria-label'), this.getAttribute('placeholder'), this.getAttribute('maxlength'), this.getAttribute('pattern')]);
  const state = JSON.stringify([fingerprint, this.value]);
  if (expected !== null && (text === null ? state !== expected : fingerprint !== JSON.parse(expected)[0])) return null;
  if (select || requireActive) {
    let active = document.activeElement;
    while (active?.shadowRoot?.activeElement) active = active.shadowRoot.activeElement;
    if (active !== this) return null;
    if (select) this.select();
  }
  if (text !== null && this.value !== text) return null;
  return state;
}
