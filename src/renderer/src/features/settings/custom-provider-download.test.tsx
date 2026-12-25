import type { ProviderRuntimeStatus } from "@codebot/contracts/ipc";
import { ProviderPicker } from "@codebot/ui/components/ProviderPicker";
import { fireEvent, render, screen } from "@solidjs/testing-library";
import { expect, it, vi } from "vitest";

function picker(runtimeStatus: ProviderRuntimeStatus) {
  const download = vi.fn();
  const cancel = vi.fn();
  render(() => (
    <ProviderPicker
      value="claude"
      ariaLabel="Provider"
      options={[
        { id: "claude", name: "Claude", state: "available" },
        { id: "opencode", name: "OpenCode", state: "not-installed", runtimeStatus },
      ]}
      onChange={() => undefined}
      onAddCustomProvider={() => undefined}
      onDownloadProvider={download}
      onCancelProviderDownload={cancel}
    />
  ));
  return { download, cancel };
}

it("names the program that a custom provider downloads", () => {
  const { download } = picker({ phase: "not-downloaded", progress: null, message: null, version: null });
  fireEvent.click(screen.getByText("Download OpenCode"));
  expect(download).toHaveBeenCalledWith("opencode");
});

it("keeps short words for the other actions of a custom provider", () => {
  const { cancel } = picker({ phase: "downloading", progress: 42, message: null, version: null });
  const buttons = screen.getAllByRole("button", { name: "Cancel OpenCode" });
  expect(buttons.map((button) => button.textContent)).toEqual(["Cancel", "Cancel"]);
  for (const button of buttons) fireEvent.click(button);
  expect(cancel).toHaveBeenCalledTimes(2);
});
