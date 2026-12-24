function(expected, digitsOnly) {
  const value = String(this.value ?? '');
  return digitsOnly ? value.replace(/[^0-9]/g, '') === expected.replace(/[^0-9]/g, '') : value.trim() === expected.trim();
}
