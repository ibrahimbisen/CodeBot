import { AwaitingReplies, type AwaitingReplyItem } from "@codebot/ui/features/conversation/AwaitingReplies";
import { TaskList } from "@codebot/ui/features/conversation/TaskList";
import { ServerStatusDialog } from "@codebot/ui/features/servers/ServerStatusDialog";
import { render, screen } from "@solidjs/testing-library";
import { describe, expect, it } from "vitest";

const reply = (id: string): AwaitingReplyItem => ({ id, name: id, state: "asked" });

describe("a text with a number", () => {
  it("names one reply and two replies", () => {
    render(() => <AwaitingReplies items={[reply("Maya")]} />);
    expect(screen.getByText("0 of 1 reply in")).toBeInTheDocument();
    render(() => <AwaitingReplies items={[reply("Theo"), reply("Ada")]} />);
    expect(screen.getByText("0 of 2 replies in")).toBeInTheDocument();
  });

  it("names one task", () => {
    render(() => <TaskList items={[{ id: "1", label: "Read the plan", state: "done" }]} />);
    expect(screen.getByText("1 of 1 task done")).toBeInTheDocument();
  });

  it("names the last second before a new connection", () => {
    render(() => (
      <ServerStatusDialog
        open
        onClose={() => undefined}
        name="Studio"
        title="Connecting to Studio"
        phase="connecting"
        initial
        remainingSeconds={1}
        since={0}
      />
    ));
    expect(screen.getByText("Next attempt in 1 second.")).toBeInTheDocument();
  });
});
