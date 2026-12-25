import { fireEvent, render, screen, within } from "@solidjs/testing-library";
import { afterEach, expect, it, vi } from "vitest";
import { PlatformProvider } from "../../platform";
import { createMockCodeBot } from "../../preview/mock-codebot";
import { RailHelpMenu } from "../window/RailHelpMenu";
import { WhatsNewOverlay } from "./WhatsNewOverlay";
import { useWhatsNew, WhatsNewProvider } from "./whats-new-context";

const RELEASES = [
  { version: "0.81.0", date: "2026-12-10", notices: [], groups: [{ type: "added", items: ["Maps have pins."] }] },
  { version: "0.80.9", date: "2026-12-01", notices: [], groups: [{ type: "added", items: ["Folders have colors."] }] },
];

let end: (() => void) | undefined;
afterEach(() => end?.());

function Rail() {
  const whatsNew = useWhatsNew();
  return (
    <RailHelpMenu
      version={whatsNew.state.current}
      onOpenWhatsNew={whatsNew.reopen}
      onOpenLink={() => {}}
      onOpenUrl={async () => {}}
    />
  );
}

it("opens the news of the headline that a person clicks", async () => {
  const before = window.codebot;
  const mock = createMockCodeBot({});
  window.codebot = mock.api;
  const fetching = vi.spyOn(globalThis, "fetch").mockImplementation(async () => Response.json(RELEASES));
  end = () => {
    fetching.mockRestore();
    mock.dispose();
    window.codebot = before;
  };
  render(() => (
    <PlatformProvider>
      <WhatsNewProvider>
        <Rail />
        <WhatsNewOverlay ready />
      </WhatsNewProvider>
    </PlatformProvider>
  ));

  const open = async (headline: string) => {
    fireEvent.pointerDown(await screen.findByRole("button", { name: "Help" }), { button: 0, pointerType: "mouse" });
    fireEvent.keyDown(await screen.findByRole("menuitem", { name: new RegExp(headline, "u") }), { key: "Enter" });
    return within(await screen.findByRole("dialog"));
  };

  const older = await open("Folders have colors");
  await older.findByText(/0\.80\.9/u);
  await older.findByText("Folders have colors.");
  expect(older.queryByText("Maps have pins.")).toBeNull();
});
