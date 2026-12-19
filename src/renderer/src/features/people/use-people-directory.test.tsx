import { EMPTY_PEOPLE_DIRECTORY } from "@codebot/contracts/chat-invitations";
import { createRoot, createSignal, flush } from "solid-js";
import { afterEach, describe, expect, it, vi } from "vitest";

const auth = vi.hoisted(() => ({ id: "ada" }));

vi.mock("../account/account-context", () => ({
  useAuth: () => ({ centralAuth: () => ({ status: "signed_in", user: { id: auth.id, email: "ada@example.com" } }) }),
}));

import { forgetDirectories, usePeopleDirectory } from "./use-people-directory";

afterEach(() => {
  forgetDirectories();
  vi.unstubAllGlobals();
});

describe("usePeopleDirectory", () => {
  it("reads once while the page changes, and again after an invitation changes", () => {
    let changed: () => void = () => undefined;
    const directory = vi.fn(async () => EMPTY_PEOPLE_DIRECTORY);
    vi.stubGlobal("codebot", {
      chatInvitations: {
        directory,
        onChanged: (listener: () => void) => {
          changed = listener;
          return () => undefined;
        },
      },
    });
    const [page, setPage] = createSignal({ messages: 0 });
    const dispose = createRoot((stop) => {
      usePeopleDirectory(() => page().messages >= 0);
      return stop;
    });
    flush();
    for (let messages = 1; messages < 20; messages += 1) {
      setPage({ messages });
      flush();
    }
    expect(directory).toHaveBeenCalledTimes(1);
    changed();
    flush();
    expect(directory).toHaveBeenCalledTimes(2);
    dispose();
  });
});
