import { env } from "cloudflare:workers";
import { createIsomorphicFn } from "@tanstack/solid-start";
import { remoteSignalPlan } from "../server/remote-control-plane";
import { requireWorkerBindings } from "../server/types";

export const webClientSignalUrls = createIsomorphicFn()
  .server((): string[] => {
    const plan = remoteSignalPlan(requireWorkerBindings(env));
    return plan ? [plan.entryUrl, ...plan.homes.values()] : [];
  })
  .client((): string[] => []);
