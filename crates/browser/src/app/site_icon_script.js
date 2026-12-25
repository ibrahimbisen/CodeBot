() => {
  if (!/^https?:$/.test(location.protocol)) return { page: location.href, icons: [] };
  const wanted = 32;
  const rank = (link) => {
    if (link.type === "image/svg+xml") return 0;
    const side = Math.max(0, ...[...link.sizes].map((size) => Number.parseInt(size, 10) || 0));
    if (side === 0) return 2;
    return side >= wanted ? 1 + (side - wanted) / 10000 : 3 + (wanted - side) / 10000;
  };
  const icons = [...document.querySelectorAll("link[rel][href]")]
    .filter((link) => link.rel.toLowerCase().split(/\s+/).includes("icon"))
    .filter((link) => !link.media || matchMedia(link.media).matches)
    .map((link) => ({ url: link.href, rank: rank(link) }))
    .sort((left, right) => left.rank - right.rank)
    .slice(0, 3)
    .map((icon) => icon.url);
  return { page: location.href, icons: icons.length > 0 ? icons : [new URL("/favicon.ico", location.href).href] };
}
