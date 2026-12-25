import { fireEvent, render, screen, waitFor, within } from "@solidjs/testing-library";
import { afterEach, describe, expect, it } from "vitest";
import { PlatformProvider } from "../../platform";
import { createMockCodeBot } from "../../preview/mock-codebot";
import type { MockCrmCustomer } from "../../preview/mock-crm";
import { CrmScreen } from "./CrmScreen";
import { desktopCrmHost } from "./crm-port";

const REFUSED = "Enter a valid email address.";
const CUSTOMER: MockCrmCustomer = {
  id: "northwind",
  number: 1,
  name: "Northwind",
  statusId: "customer",
  ownerAgentId: null,
  method: null,
  currency: "EUR",
  tagIds: [],
  plans: [],
  createdAt: "2026-12-01T08:00:00.000Z",
  updatedAt: "2026-12-01T08:00:00.000Z",
  revision: 1,
  source: null,
  contactName: "",
  contactEmail: "ask Anna",
  phone: "",
  billingEmail: "",
  domain: "",
  taxId: "",
  address: "",
  stripeCustomerId: "",
  notes: "",
};

let end: (() => void) | undefined;
afterEach(() => end?.());

function crmPage() {
  const before = window.codebot;
  const mock = createMockCodeBot({ crm: { customers: [CUSTOMER] } });
  window.codebot = mock.api;
  end = () => {
    mock.dispose();
    window.codebot = before;
  };
  render(() => (
    <PlatformProvider>
      <CrmScreen serverId="local" host={desktopCrmHost("local")} agents={[]} />
    </PlatformProvider>
  ));
  const saved = async () => (await mock.api.crm.customers({}, "local")).customers.map((item) => item.contactEmail);
  return { saved };
}

async function openEmail(value: string) {
  fireEvent.click(await screen.findByRole("button", { name: `Edit Contact email: ${value}` }));
  return screen.findByRole("textbox", { name: "Contact email" });
}

describe("the email address of a customer", () => {
  it("is refused when it is no address, and the old text stays", async () => {
    const { saved } = crmPage();
    fireEvent.click(await screen.findByText("Northwind"));
    const input = await openEmail("ask Anna");
    fireEvent.blur(input);

    const again = await openEmail("ask Anna");
    fireEvent.input(again, { target: { value: "no address" } });
    fireEvent.blur(again);
    await screen.findByText(REFUSED);
    screen.getByDisplayValue("no address");
    fireEvent.keyDown(again, { key: "Escape" });
    await screen.findByRole("button", { name: "Edit Contact email: ask Anna" });
    expect(await saved()).toEqual(["ask Anna"]);
  });

  it("is saved when it is an address or more than one", async () => {
    const { saved } = crmPage();
    fireEvent.click(await screen.findByText("Northwind"));
    const input = await openEmail("ask Anna");
    fireEvent.input(input, { target: { value: "anna@" } });
    fireEvent.keyDown(input, { key: "Enter" });
    await screen.findByText(REFUSED);
    fireEvent.input(input, { target: { value: "anna@example.com, bill@example.com" } });
    await waitFor(() => expect(screen.queryByText(REFUSED)).toBeNull());
    fireEvent.keyDown(input, { key: "Enter" });
    await screen.findByRole("button", { name: "Edit Contact email: anna@example.com, bill@example.com" });
    expect(await saved()).toEqual(["anna@example.com, bill@example.com"]);
  });

  it("is refused in the form of a new customer", async () => {
    const { saved } = crmPage();
    await screen.findByText("Northwind");
    fireEvent.pointerDown(screen.getByRole("button", { name: "New" }), { button: 0, pointerType: "mouse" });
    fireEvent.keyDown(await screen.findByRole("menuitem", { name: "Customer" }), { key: "Enter" });
    const form = within(await screen.findByRole("dialog"));
    fireEvent.input(form.getByRole("textbox", { name: /^Name/u }), { target: { value: "Quarry" } });
    const email = form.getByRole("textbox", { name: "Contact email" });
    fireEvent.input(email, { target: { value: "quarry" } });
    fireEvent.click(form.getByRole("button", { name: "Add customer" }));
    await form.findByText(REFUSED);
    expect(await saved()).toHaveLength(1);
    fireEvent.input(email, { target: { value: "info@example.com" } });
    fireEvent.click(form.getByRole("button", { name: "Add customer" }));
    await waitFor(async () => expect(await saved()).toContain("info@example.com"));
  });
});
