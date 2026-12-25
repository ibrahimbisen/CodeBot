import type { CrmProposal } from "@codebot/contracts/ipc";
import { fireEvent, render, screen, within } from "@solidjs/testing-library";
import { afterEach, it } from "vitest";
import { PlatformProvider } from "../../platform";
import { createMockCodeBot } from "../../preview/mock-codebot";
import type { MockCrmCustomer } from "../../preview/mock-crm";
import { CrmScreen } from "./CrmScreen";
import { desktopCrmHost } from "./crm-port";

const CREATED = "2026-12-01T08:00:00.000Z";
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
  createdAt: CREATED,
  updatedAt: CREATED,
  revision: 1,
  source: null,
  contactName: "",
  contactEmail: "anna@example.com",
  phone: "",
  billingEmail: "",
  domain: "",
  taxId: "",
  address: "",
  stripeCustomerId: "",
  notes: "",
};

function suggestion(id: string, change: CrmProposal["change"]): CrmProposal {
  return { id, agentId: "sales", customerId: "northwind", threadId: null, reason: "", change, createdAt: CREATED };
}

let end: (() => void) | undefined;
afterEach(() => end?.());

it("shows the values that a suggestion changes", async () => {
  const before = window.codebot;
  const mock = createMockCodeBot({
    crm: {
      customers: [CUSTOMER],
      agentIds: ["sales"],
      proposals: [
        suggestion("email", {
          kind: "customer-update",
          customerId: "northwind",
          patch: { contactEmail: "bill@example.com", phone: "+1 555 0100" },
        }),
        suggestion("new", {
          kind: "payment-create",
          payment: {
            customerId: "northwind",
            label: "Setup",
            amountMinor: 5000,
            dueOn: "2027-01-15",
            method: "stripe",
          },
        }),
      ],
    },
  });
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

  fireEvent.click(await screen.findByRole("button", { name: /^Suggestions/u }));
  const change = within(await screen.findByRole("listitem", { name: "Change Contact email and Phone of Northwind" }));
  change.getByText("anna@example.com");
  change.getByText("bill@example.com");
  change.getByText("+1 555 0100");

  const payment = within(screen.getByRole("listitem", { name: /^Add a payment of €50.00 for Northwind/u }));
  payment.getByText("Setup");
  payment.getByText("Stripe");
});
