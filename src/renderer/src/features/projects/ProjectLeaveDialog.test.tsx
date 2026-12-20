import { render, screen, waitFor } from "@solidjs/testing-library";
import { beforeEach, describe, expect, it, vi } from "vitest";
import { ProjectLeaveDialog } from "./ProjectLeaveDialog";

const host = vi.hoisted(() => ({
  gone: false,
  leave: vi.fn(async (_id: string): Promise<undefined> => undefined),
  warning: vi.fn(),
}));

vi.mock("../../action-toast", () => ({ actionToast: { warning: host.warning } }));

vi.mock("./projects-context", () => ({
  useProjects: () => ({
    project: () =>
      host.gone ? undefined : { id: "p1", name: "Docs site", sharing: { myLevel: "chat", ownerName: "Anna" } },
    leaveProject: host.leave,
  }),
}));

beforeEach(() => {
  host.gone = false;
  host.warning.mockClear();
  host.leave.mockClear();
});

describe("the leave dialog", () => {
  it("names the project and the owner, then leaves and closes", async () => {
    host.leave.mockImplementationOnce(async () => {
      host.gone = true;
      return undefined;
    });
    const onClose = vi.fn();
    render(() => <ProjectLeaveDialog projectId="p1" onClose={onClose} />);
    expect(await screen.findByText("Leave Docs site?")).toBeTruthy();
    expect(screen.getByText(/Anna can share it again/)).toBeTruthy();
    screen.getByRole("button", { name: "Leave" }).click();
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(host.leave).toHaveBeenCalledWith("p1");
    expect(host.warning).not.toHaveBeenCalled();
  });

  it("says so when the project stays because it is shared with everyone", async () => {
    const onClose = vi.fn();
    render(() => <ProjectLeaveDialog projectId="p1" onClose={onClose} />);
    (await screen.findByRole("button", { name: "Leave" })).click();
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(host.warning).toHaveBeenCalledWith(
      "You still see this project, because it is shared with everyone on this server.",
    );
  });

  it("stays open and shows an error when the leave fails", async () => {
    host.leave.mockRejectedValueOnce(new Error("no"));
    const onClose = vi.fn();
    render(() => <ProjectLeaveDialog projectId="p1" onClose={onClose} />);
    (await screen.findByRole("button", { name: "Leave" })).click();
    await waitFor(() => expect(screen.getByRole("alert")).toBeTruthy());
    expect(onClose).not.toHaveBeenCalled();
  });
});
