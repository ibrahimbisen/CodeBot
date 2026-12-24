function(expected) {
  if (JSON.stringify([this.isConnected, location.origin, this.localName, this.type, this.id, this.name, this.getAttribute('autocomplete'), this.getAttribute('aria-label'), this.form?.action, this.form?.method]) !== expected || this.disabled || this.readOnly) throw new Error('The card field changed. Take a fresh snapshot.');
  this.select();
}
