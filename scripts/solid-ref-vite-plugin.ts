import type { Plugin } from "vite";

const REF_GETTER = /_\$ref\(\(\) => \{\s*return (_ref\$\d*);\s*\}, /g;

export function releaseSolidRefs(): Plugin {
  return {
    name: "codebot-release-solid-refs",
    transform(code) {
      if (!code.includes("_$ref(")) return null;
      const released = code.replace(REF_GETTER, (_match, previous: string) => `_$ref(Object.bind(null, ${previous}), `);
      return released === code ? null : { code: released, map: null };
    },
  };
}
