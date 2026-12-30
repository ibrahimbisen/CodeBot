import type { ProjectScripts } from "@codebot/contracts/ipc";
import { render, screen, waitFor } from "@solidjs/testing-library";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { projectScopeKey } from "../terminal/terminal-sessions";
import { answerSetupQuestion, runSetupScript, saveProjectScripts } from "./dev-servers-store";
import { SetupScriptQuestion } from "./SetupScriptQuestion";

const start = vi.fn(async (_launch: { command: string }) => ({}));
let file: ProjectScripts;

function scripts(command: string, runSetupOnNewChat = true): ProjectScripts {
  const setup = { id: "setup", name: "Setup", command, runAs: "server" } as const;
  return { scripts: [setup], setupScriptId: "setup", runSetupOnNewChat };
}

const newChat = (project = "p1") => runSetupScript(projectScopeKey("local", project), `/${project}`);
const started = () => start.mock.calls.map(([launch]) => launch.command);

beforeEach(async () => {
  await answerSetupQuestion(false);
  window.localStorage.clear();
  start.mockClear();
  Object.assign(window, {
    codebot: {
      projectScripts: {
        get: async () => file,
        save: async (input: { scripts: ProjectScripts }) => {
          file = input.scripts;
          return file;
        },
      },
      devServers: { start, list: async () => [], onChanged: () => () => {}, onOutput: () => () => {} },
    },
  });
});

describe("the setup script of a new chat", () => {
  it("asks for a command of the project folder once, and then starts it by itself", async () => {
    file = scripts("npm install");
    render(() => <SetupScriptQuestion />);
    await newChat();
    expect(await screen.findByText("npm install")).toBeTruthy();
    expect(started()).toEqual([]);
    screen.getByRole("button", { name: "Run" }).click();
    await waitFor(() => expect(started()).toEqual(["npm install"]));
    await newChat();
    expect(started()).toEqual(["npm install", "npm install"]);
    expect(screen.queryByText("npm install")).toBeNull();
  });

  it("asks again for another command and for another project", async () => {
    file = scripts("npm install");
    render(() => <SetupScriptQuestion />);
    await newChat();
    (await screen.findByRole("button", { name: "Run" })).click();
    await waitFor(() => expect(started()).toHaveLength(1));
    file = scripts("npm install; ./other");
    await newChat();
    expect(await screen.findByText("npm install; ./other")).toBeTruthy();
    screen.getByRole("button", { name: "Do not run" }).click();
    await waitFor(() => expect(screen.queryByText("npm install; ./other")).toBeNull());
    file = scripts("npm install");
    await newChat("p2");
    expect(await screen.findByText("npm install")).toBeTruthy();
    expect(started()).toHaveLength(1);
  });

  it("does not ask twice for a command that the user refused", async () => {
    file = scripts("npm install");
    render(() => <SetupScriptQuestion />);
    await newChat();
    (await screen.findByRole("button", { name: "Do not run" })).click();
    await waitFor(() => expect(screen.queryByText("npm install")).toBeNull());
    await newChat();
    expect(screen.queryByText("npm install")).toBeNull();
    expect(started()).toEqual([]);
  });

  it("starts a command that the user saved in the dialog without a question", async () => {
    render(() => <SetupScriptQuestion />);
    await saveProjectScripts(projectScopeKey("local", "p1"), "/p1", scripts("make setup", false));
    await newChat();
    expect(started()).toEqual([]);
    await saveProjectScripts(projectScopeKey("local", "p1"), "/p1", scripts("make setup"));
    await newChat();
    expect(started()).toEqual(["make setup"]);
    expect(screen.queryByText("make setup")).toBeNull();
  });
});
