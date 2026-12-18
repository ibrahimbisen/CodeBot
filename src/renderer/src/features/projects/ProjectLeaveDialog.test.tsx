import { render, screen, waitFor } from "@solidjs/testing-library";
import { describe, expect, it, vi } from "vitest";
import { ProjectLeaveDialog } from "./ProjectLeaveDialog";

const host = vi.hoisted(() => ({ leave: vi.fn(async (_id: string) => undefined) }));

vi.mock("./projects-context", () => ({
  useProjects: () => ({
    project: () => ({ id: "p1", name: "Docs site", sharing: { myLevel: "chat", ownerName: "Anna" } }),
    leaveProject: host.leave,
  }),
}));

describe("the leave dialog", () => {
  it("names the project and the owner, then leaves and closes", async () => {
    const onClose = vi.fn();
    render(() => <ProjectLeaveDialog projectId="p1" onClose={onClose} />);
    expect(await screen.findByText("Leave Docs site?")).toBeTruthy();
    expect(screen.getByText(/Anna can share it again/)).toBeTruthy();
    screen.getByRole("button", { name: "Leave" }).click();
    await waitFor(() => expect(onClose).toHaveBeenCalled());
    expect(host.leave).toHaveBeenCalledWith("p1");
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
