import { fireEvent, render, screen } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { ClosedMainChat, EndedChat, ViewOnlyNote, WithheldThreadLink } from "./ProjectChatNotices";
import type { AgentProjectScope } from "./project-scope";

const scope = (value: Partial<AgentProjectScope> = {}): AgentProjectScope => ({
  projectId: "p1",
  projectName: "Docs site",
  level: "chat",
  picked: true,
  ownerName: "Anna",
  mainChatShared: false,
  mainChatKnown: true,
  chatCount: 3,
  ...value,
});

describe("the main chat that is not shared", () => {
  it("names the agent and offers a new chat to a member who can chat", () => {
    const start = vi.fn();
    render(() => <ClosedMainChat agentName="Ada" scope={scope()} onNewChat={start} />);
    expect(screen.getByRole("heading", { name: "The main chat of Ada is not shared with you" })).toBeTruthy();
    expect(screen.getByText("You can read the chats that Anna picked, or start your own.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "New chat" }));
    expect(start).toHaveBeenCalledOnce();
  });

  it("gives a view member no composer and no New chat button", () => {
    render(() => <ClosedMainChat agentName="Ada" scope={scope({ level: "view" })} onNewChat={vi.fn()} />);
    expect(screen.getByText("You can read the chats that Anna picked. They are in the list.")).toBeTruthy();
    expect(screen.queryByRole("button")).toBeNull();
    expect(screen.queryByRole("textbox")).toBeNull();
  });

  it("says that nothing is shared yet when the project has no chat for the member", () => {
    render(() => (
      <ClosedMainChat agentName="Ada" scope={scope({ level: "view", chatCount: 0 })} onNewChat={undefined} />
    ));
    expect(screen.getByText("No chat of this project is shared with you yet. Ask Anna.")).toBeTruthy();
  });

  it("offers a first chat to a member who can chat when nothing is shared", () => {
    render(() => <ClosedMainChat agentName="Ada" scope={scope({ chatCount: 0 })} onNewChat={vi.fn()} />);
    expect(screen.getByText("No chat of this project is shared with you yet. You can start one.")).toBeTruthy();
    expect(screen.getByRole("button", { name: "New chat" })).toBeTruthy();
  });

  it("names the host owner when the project has no owner name, and wraps a long agent name", () => {
    const longName = "A-very-long-agent-name-without-any-break-that-keeps-going-and-going-and-going-and-going";
    render(() => <ClosedMainChat agentName={longName} scope={scope({ ownerName: null })} onNewChat={undefined} />);
    expect(screen.getByRole("heading").textContent).toContain(longName);
    expect(screen.getByText(/The owner of this server picked/)).toBeTruthy();
  });
});

describe("a chat that is no longer shared", () => {
  it("tells who changed what and closes", () => {
    const close = vi.fn();
    render(() => <EndedChat owner="Anna" project="Docs site" onClose={close} />);
    expect(screen.getByRole("status")).toBeTruthy();
    expect(screen.getByRole("heading", { name: "This chat is no longer shared with you" })).toBeTruthy();
    expect(screen.getByText("Anna changed the sharing of Docs site.")).toBeTruthy();
    fireEvent.click(screen.getByRole("button", { name: "Close" }));
    expect(close).toHaveBeenCalledOnce();
  });
});

describe("the view only note and the report link", () => {
  it("says that the member can read but not write", () => {
    render(() => <ViewOnlyNote owner="Anna" />);
    expect(screen.getByRole("note").textContent).toBe("You can read this chat. Anna did not allow you to write.");
  });

  it("opens the thread of a withheld report", () => {
    const open = vi.fn();
    render(() => <WithheldThreadLink onOpen={open} />);
    fireEvent.click(screen.getByRole("button", { name: "Open thread" }));
    expect(open).toHaveBeenCalledOnce();
  });
});
