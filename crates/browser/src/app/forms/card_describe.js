function() {
  const description = (function() {
  const form = this.form;
  const sendsGet = (element) => element.hasAttribute('formmethod') && element.getAttribute('formmethod').trim().toLowerCase() === 'get';
  return {
    connected: this.isConnected && this.ownerDocument === document,
    secure: location.protocol === 'https:' && window.isSecureContext,
    origin: location.origin,
    tag: this.localName,
    type: typeof this.type === 'string' ? this.type : '',
    multiple: this.multiple === true,
    disabled: this.disabled === true || this.readOnly === true,
    maxLength: typeof this.maxLength === 'number' ? this.maxLength : -1,
    placeholder: this.getAttribute('placeholder') ?? '',
    sendsGet: !!form && ((form.getAttribute('method') ?? '').trim().toLowerCase() === 'get' || [...form.elements].some(sendsGet)),
    network: performance.getEntriesByType('navigation')[0]?.workerStart === 0,
  };
}).call(this);
  const box = this.getBoundingClientRect();
  description.place = JSON.stringify([box.x, box.y, box.width, box.height]);
  return description;
}
