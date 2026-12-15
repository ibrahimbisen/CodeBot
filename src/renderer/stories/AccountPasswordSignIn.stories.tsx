import type { AccountPasswordSignInInput, AccountPasswordSignInResult } from "@codebot/contracts/ipc";
import { AccountPasswordSignIn } from "@codebot/ui/features/account/AccountPasswordSignIn";
import type { Meta, StoryObj } from "storybook-solidjs-vite";

const STORY_PASSWORD = "password";
const STORY_TAKEN_EMAIL = "taken@example.com";
const STORY_DELAY_MS = 700;

async function storySubmit(input: AccountPasswordSignInInput): Promise<AccountPasswordSignInResult> {
  await new Promise((resolve) => window.setTimeout(resolve, STORY_DELAY_MS));
  if (input.createAccount && input.email === STORY_TAKEN_EMAIL) return { ok: false, problem: "email_taken" };
  if (input.email === "offline@example.com") return { ok: false, problem: "unreachable" };
  if (input.password !== STORY_PASSWORD) return { ok: false, problem: "wrong_password" };
  return { ok: true, state: { status: "signed_out" } };
}

const meta = {
  title: "Auth/AccountPasswordSignIn",
  component: AccountPasswordSignIn,
  args: { canCreateAccount: true, signedInUser: "Norbert", onSubmit: storySubmit },
  decorators: [
    (Story) => (
      <div style={{ padding: "32px", "max-width": "560px", margin: "0 auto" }}>
        <Story />
      </div>
    ),
  ],
  parameters: {
    docs: {
      description: {
        component: `Use the password "${STORY_PASSWORD}" to sign in. ${STORY_TAKEN_EMAIL} is taken; offline@example.com cannot reach the server.`,
      },
    },
  },
} satisfies Meta<typeof AccountPasswordSignIn>;

export default meta;
type Story = StoryObj<typeof meta>;

export const SignIn: Story = {};

export const CreateAccount: Story = {
  args: { initialMode: "create" },
};

export const SignInOnly: Story = {
  args: { canCreateAccount: false },
};
