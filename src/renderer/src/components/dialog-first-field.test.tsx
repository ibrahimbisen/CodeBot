import { buttonVariants, Dialog, DropdownMenu, focusFirstField, IconButton, Input, X } from "@codebot/ui";
import { fireEvent, render, screen, waitFor } from "@solidjs/testing-library";
import { createSignal, Show } from "solid-js";
import { describe, expect, it } from "vitest";

function Page(props: { field: boolean; plain?: boolean }) {
  const [open, setOpen] = createSignal(false);
  return (
    <>
      <DropdownMenu.Root>
        <DropdownMenu.Trigger class={buttonVariants({})}>New item</DropdownMenu.Trigger>
        <DropdownMenu.Portal>
          <DropdownMenu.Content>
            <Show
              when={props.plain}
              fallback={<DropdownMenu.Item onSelectAfterClose={() => setOpen(true)}>Login</DropdownMenu.Item>}
            >
              <DropdownMenu.Item onSelect={() => setOpen(true)}>Login</DropdownMenu.Item>
            </Show>
          </DropdownMenu.Content>
        </DropdownMenu.Portal>
      </DropdownMenu.Root>
      <Dialog.Root open={open()} onOpenChange={setOpen}>
        <Dialog.Portal>
          <Dialog.Overlay>
            <Dialog.Content onOpenAutoFocus={focusFirstField}>
              <Dialog.Title>New login</Dialog.Title>
              <IconButton label="Close" onClick={() => setOpen(false)}>
                <X />
              </IconButton>
              <Input aria-label="Link" value="https://example.com" readonly />
              <Show when={props.field}>
                <Input aria-label="Name" />
              </Show>
            </Dialog.Content>
          </Dialog.Overlay>
        </Dialog.Portal>
      </Dialog.Root>
    </>
  );
}

async function openFromMenu() {
  const menu = screen.getByRole("button", { name: "New item" });
  fireEvent.pointerDown(menu, { button: 0, pointerType: "mouse" });
  const item = await screen.findByRole("menuitem", { name: "Login" });
  item.focus();
  fireEvent.keyDown(item, { key: "Enter" });
  await screen.findByRole("dialog");
  return menu;
}

describe("a window with fields", () => {
  it.each([
    { plain: false, when: "after the menu closes" },
    { plain: true, when: "while the menu closes" },
  ])("puts the focus into the first field and gives it back, opened $when", async ({ plain }) => {
    render(() => <Page field plain={plain} />);
    const menu = await openFromMenu();
    const name = screen.getByRole("textbox", { name: "Name" });
    await waitFor(() => expect(name).toHaveFocus());
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    await waitFor(() => expect(screen.queryByRole("dialog")).toBeNull());
    await waitFor(() => expect(menu).toHaveFocus());
  });

  it("starts at the first button when there is nothing to type", async () => {
    render(() => <Page field={false} />);
    await openFromMenu();
    const close = screen.getByRole("button", { name: "Close" });
    await waitFor(() => expect(close).toHaveFocus());
  });
});
