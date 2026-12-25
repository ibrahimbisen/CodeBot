import { BrowserSiteIcon } from "@codebot/ui/features/browser/BrowserTabIcon";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { createSignal } from "solid-js";
import { expect, it } from "vitest";

const FIRST = "data:image/png;base64,Zmlyc3Q=";
const SECOND = "data:image/png;base64,c2Vjb25k";

it("shows the icon of the site, and the other sign when there is no icon or a broken one", async () => {
  const [icon, setIcon] = createSignal<string | undefined>(undefined);
  render(() => <BrowserSiteIcon icon={icon()} fallback={<span>Agent</span>} />);
  expect(screen.getByText("Agent")).toBeInTheDocument();

  setIcon(FIRST);
  expect(await screen.findByRole("presentation")).toHaveAttribute("src", FIRST);
  expect(screen.queryByText("Agent")).toBeNull();

  fireEvent.error(screen.getByRole("presentation"));
  expect(await screen.findByText("Agent")).toBeInTheDocument();

  setIcon(SECOND);
  expect(await screen.findByRole("presentation")).toHaveAttribute("src", SECOND);
});
