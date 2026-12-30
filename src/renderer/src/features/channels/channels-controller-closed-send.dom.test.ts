// biome-ignore-all lint/nursery/noUnsafeTypeAssertion: a stub, only the members this test reads exist.
import type { ChannelPage } from "@codebot/contracts/ipc";
import { createRoot, flush } from "solid-js";
import { describe, expect, it, vi } from "vitest";
import { createChannelsController } from "./channels-controller";
import type { ChannelsPort } from "./channels-port";

describe("a channel message that is sent while the server changes", () => {
  it("is accepted also when the channel cannot be read after it", async () => {
    let accept: () => void = () => undefined;
    const port = {
      groupChat: undefined,
      agent: {
        listChannels: async () => [],
        readChannel: vi.fn(async (): Promise<ChannelPage> => Promise.reject(new Error("Unknown channel."))),
        channelCommand: () =>
          new Promise<void>((resolve) => {
            accept = resolve;
          }),
      },
    } as unknown as ChannelsPort;
    let controller!: ReturnType<typeof createChannelsController>;
    const dispose = createRoot((disposeRoot) => {
      controller = createChannelsController({
        port: () => port,
        agents: () => [],
        scopeKey: () => "account",
        readSelection: () => null,
        writeSelection: () => {},
        supported: () => true,
        beforeOpen: () => {},
      } as unknown as Parameters<typeof createChannelsController>[0]);
      return disposeRoot;
    });
    flush();
    await Promise.resolve();
    expect(controller.current()).toBe(true);
    const sent = controller.send({
      type: "send",
      operationId: "op-1",
      channelId: "chat-1",
      text: "hi",
      recipientAgentId: null,
      replyToMessageId: null,
      attachmentDraftIds: [],
    });
    dispose();
    accept();
    expect(await sent).toBeNull();
    expect(controller.current()).toBe(false);
  });
});
