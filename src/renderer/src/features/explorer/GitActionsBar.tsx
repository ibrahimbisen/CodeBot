import {
  type ExplorerGitActionPlan,
  type ExplorerGitActionResult,
  type ExplorerScope,
  GIT_TEXT_LIMITS,
  type GitTextDraft,
  LOCAL_SERVER_ID,
} from "@codebot/contracts/ipc";
import {
  Alert,
  AlertDescription,
  Button,
  Dialog,
  ExternalLink,
  Field,
  GitCommitHorizontal,
  GitPullRequest,
  Heading,
  IconButton,
  Input,
  Spinner,
  SwitchField,
  Text,
  Textarea,
  Upload,
  X,
} from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import type { JSX } from "@solidjs/web";
import { createMemo, createSignal, createStore, For, Match, onSettled, Show, Switch } from "solid-js";
import { type GitActionsPort, gitActionsPort } from "./git-actions-port";

export type GitAction = "commit" | "push" | "pull-request";

export interface GitActionTarget {
  root: string;
  repository: string | undefined;
  paths: string[] | null;
  count: number;
  others: boolean;
}

export interface GitActionsBarProps {
  serverId: string;
  scope: ExplorerScope;
  target: GitActionTarget | null;
  port?: GitActionsPort | undefined;
}

const ACTION_TEXT = {
  commit: "explorer.gitActions.commit",
  push: "explorer.gitActions.commitPush",
  "pull-request": "explorer.gitActions.commitPushPr",
} as const;

const DRAFT_DIFF_CHARS = GIT_TEXT_LIMITS.diff - 2_000;

function folderName(path: string): string {
  const parts = path.split(/[\\/]/u).filter(Boolean);
  return parts.at(-1) ?? path;
}

interface FormState {
  status: "preparing" | "ready" | "running" | "done";
  plan: ExplorerGitActionPlan | null;
  message: string;
  newBranch: boolean;
  branch: string;
  title: string;
  body: string;
  drafting: boolean;
  draftError: unknown;
  error: unknown;
  result: ExplorerGitActionResult | null;
  openedInBrowser: boolean;
}

function GitActionsDialog(props: {
  action: GitAction;
  serverId: string;
  scope: ExplorerScope;
  target: GitActionTarget;
  port: GitActionsPort;
  onClose: () => void;
}): JSX.Element {
  const { t, errorMessage } = useText();
  const [form, setForm] = createStore<FormState>({
    status: "preparing",
    plan: null,
    message: "",
    newBranch: false,
    branch: "",
    title: "",
    body: "",
    drafting: false,
    draftError: null,
    error: null,
    result: null,
    openedInBrowser: false,
  });
  const pushes = () => props.action !== "commit";
  const wantsPullRequest = () => props.action === "pull-request";
  const plan = () => form.plan;
  const onDefault = () => {
    const current = plan();
    return current !== null && current.branch !== null && current.branch === current.defaultBranch;
  };
  const needsBranch = () => pushes() && onDefault();
  const repositoryName = () => folderName(plan()?.repository ?? props.target.repository ?? props.target.root);
  const hasRemote = () => plan()?.remote != null;
  const detached = () => plan()?.state === "ready" && plan()?.branch === null;
  const canPullRequest = () => plan()?.webUrl != null;
  const blocked = () => pushes() && (!hasRemote() || (detached() && !form.newBranch));
  const branchMissing = () => form.newBranch && form.branch.trim() === "";
  const titleMissing = () => wantsPullRequest() && canPullRequest() && form.title.trim() === "";
  const startDisabled = () =>
    form.status !== "ready" || form.message.trim() === "" || blocked() || branchMissing() || titleMissing();
  const title = () => t(ACTION_TEXT[props.action]);

  async function draft(current: ExplorerGitActionPlan): Promise<void> {
    setForm((state) => {
      state.drafting = true;
      state.draftError = null;
    });
    try {
      const text: GitTextDraft = await props.port.draft(
        {
          agentId: props.scope.agentId,
          diff: current.diff.slice(0, DRAFT_DIFF_CHARS),
          currentBranch: current.branch,
          branch: needsBranch() || (pushes() && current.branch === null),
          pullRequest: wantsPullRequest() && current.webUrl !== null,
        },
        props.serverId,
      );
      setForm((state) => {
        state.message = text.message;
        if (text.branch !== null) state.branch = text.branch;
        if (text.title !== null) state.title = text.title;
        if (text.body !== null) state.body = text.body;
      });
    } catch (error) {
      setForm((state) => {
        state.draftError = error;
      });
    } finally {
      setForm((state) => {
        state.drafting = false;
      });
    }
  }

  async function prepare(): Promise<void> {
    try {
      const current = await props.port.plan(
        {
          scope: props.scope,
          root: props.target.root,
          ...(props.target.repository === undefined ? {} : { repository: props.target.repository }),
          paths: props.target.paths,
        },
        props.serverId,
      );
      setForm((state) => {
        state.plan = current;
        state.newBranch = pushes() && (current.branch === null || current.branch === current.defaultBranch);
        state.status = "ready";
      });
      if (current.state === "ready") await draft(current);
    } catch (error) {
      setForm((state) => {
        state.error = error;
        state.status = "ready";
      });
    }
  }

  async function start(): Promise<void> {
    if (startDisabled()) return;
    setForm((state) => {
      state.status = "running";
      state.error = null;
    });
    try {
      const result = await props.port.run(
        {
          scope: props.scope,
          root: props.target.root,
          ...(props.target.repository === undefined ? {} : { repository: props.target.repository }),
          paths: props.target.paths,
          message: form.message,
          branch: form.newBranch ? form.branch.trim() : null,
          push: pushes(),
          pushToDefault: pushes() && !form.newBranch,
          pullRequest: wantsPullRequest() && canPullRequest() ? { title: form.title.trim(), body: form.body } : null,
        },
        props.serverId,
      );
      const openCompare = result.pullRequestUrl === null && result.compareUrl !== null;
      if (openCompare && result.compareUrl !== null) await props.port.openUrl(result.compareUrl).catch(() => undefined);
      setForm((state) => {
        state.result = result;
        state.openedInBrowser = openCompare;
        state.status = "done";
      });
    } catch (error) {
      setForm((state) => {
        state.error = error;
        state.status = "ready";
      });
    }
  }

  onSettled(() => {
    void prepare();
  });

  const scopeText = () =>
    props.target.paths === null
      ? t("explorer.gitActions.scopeAll", { repository: repositoryName() })
      : t("explorer.gitActions.scopeChat", { count: props.target.count, repository: repositoryName() });

  const notes = createMemo(() => {
    const current = plan();
    if (current === null || current.state !== "ready") return [];
    const list: { tone: "neutral" | "warning"; text: string }[] = [];
    if (props.target.others)
      list.push({
        tone: "warning",
        text: t("explorer.gitActions.otherRepositories", { repository: repositoryName() }),
      });
    const hooks = current.hooks.filter((hook) => pushes() || hook !== "pre-push");
    if (hooks.length > 0)
      list.push({ tone: "warning", text: t("explorer.gitActions.hooks", { hooks: hooks.join(", ") }) });
    if (!pushes()) return list;
    if (current.remote === null) {
      list.push({ tone: "warning", text: t("explorer.gitActions.noRemote") });
      return list;
    }
    if (current.branch === null && !form.newBranch)
      list.push({ tone: "warning", text: t("explorer.gitActions.detached") });
    if (needsBranch() && form.newBranch)
      list.push({ tone: "neutral", text: t("explorer.gitActions.defaultBranch", { branch: current.branch ?? "" }) });
    if (needsBranch() && !form.newBranch)
      list.push({ tone: "warning", text: t("explorer.gitActions.pushToDefault", { branch: current.branch ?? "" }) });
    if (current.upstream === null || form.newBranch)
      list.push({ tone: "neutral", text: t("explorer.gitActions.noUpstream", { remote: current.remote }) });
    if (wantsPullRequest())
      list.push(
        current.webUrl === null
          ? { tone: "warning", text: t("explorer.gitActions.notGithub") }
          : {
              tone: "neutral",
              text: t(current.gh === "ready" ? "explorer.gitActions.prWithGh" : "explorer.gitActions.prInBrowser"),
            },
      );
    return list;
  });

  return (
    <Dialog.Root open onOpenChange={(next) => !next && form.status !== "running" && props.onClose()}>
      <Dialog.Portal>
        <Dialog.Overlay class="custom-provider-backdrop">
          <Dialog.Content
            as="section"
            class="custom-provider-dialog git-actions-dialog"
            aria-busy={form.status === "preparing" || form.status === "running" || form.drafting ? "true" : "false"}
          >
            <Dialog.Title class="sr-only">{title()}</Dialog.Title>
            <header class="custom-provider-header">
              <span class="custom-provider-mark" aria-hidden="true">
                <Show when={wantsPullRequest()} fallback={<GitCommitHorizontal />}>
                  <GitPullRequest />
                </Show>
              </span>
              <div class="custom-provider-title">
                <Heading as="h2" size="md">
                  {title()}
                </Heading>
                <Text tone="secondary" variant="caption">
                  {t("explorer.gitActions.subtitle")}
                </Text>
              </div>
              <IconButton
                class="custom-provider-close"
                label={t("common.close")}
                variant="ghost"
                disabled={form.status === "running"}
                onClick={props.onClose}
              >
                <X />
              </IconButton>
            </header>
            <form
              class="custom-provider-body"
              onSubmit={(event) => {
                event.preventDefault();
                void start();
              }}
            >
              <Switch>
                <Match when={form.status === "preparing"}>
                  <div class="git-actions-state">
                    <Spinner />
                    <Text tone="secondary">{t("explorer.gitActions.preparing")}</Text>
                  </div>
                </Match>
                <Match when={form.status === "done" && form.result}>
                  {(result) => (
                    <GitActionsResult result={result()} openedInBrowser={form.openedInBrowser} port={props.port} />
                  )}
                </Match>
                <Match when={plan()?.state === "git-missing"}>
                  <Alert tone="warning">
                    <AlertDescription>{t("explorer.git.missing")}</AlertDescription>
                  </Alert>
                </Match>
                <Match when={plan()?.state === "not-repository"}>
                  <Alert tone="warning">
                    <AlertDescription>{t("explorer.git.notRepository")}</AlertDescription>
                  </Alert>
                </Match>
                <Match when={plan()}>
                  <div class="custom-provider-form git-actions-form">
                    <Text tone="secondary" variant="caption">
                      {scopeText()}
                    </Text>
                    <Show when={form.draftError}>
                      <Alert tone="warning">
                        <AlertDescription>
                          {errorMessage(form.draftError, t("error.agent.gitTextFailed"))}
                        </AlertDescription>
                      </Alert>
                    </Show>
                    <Field label={t("explorer.gitActions.message")}>
                      <Textarea
                        class="git-actions-message"
                        rows={5}
                        value={form.message}
                        disabled={form.drafting || form.status === "running"}
                        maxlength={GIT_TEXT_LIMITS.message}
                        spellcheck
                        onValueChange={(message) =>
                          setForm((state) => {
                            state.message = message;
                          })
                        }
                      />
                    </Field>
                    <Show when={pushes() && hasRemote()}>
                      <SwitchField
                        label={t("explorer.gitActions.newBranch")}
                        description={t("explorer.gitActions.newBranchDescription")}
                        checked={form.newBranch}
                        disabled={form.status === "running"}
                        onChange={(checked: boolean) =>
                          setForm((state) => {
                            state.newBranch = checked;
                          })
                        }
                      />
                      <Show when={form.newBranch}>
                        <Field label={t("explorer.gitActions.branchName")}>
                          <Input
                            value={form.branch}
                            disabled={form.drafting || form.status === "running"}
                            maxlength={GIT_TEXT_LIMITS.branch}
                            autocomplete="off"
                            spellcheck={false}
                            onValueChange={(branch) =>
                              setForm((state) => {
                                state.branch = branch;
                              })
                            }
                          />
                        </Field>
                      </Show>
                    </Show>
                    <Show when={wantsPullRequest() && canPullRequest()}>
                      <Field label={t("explorer.gitActions.prTitle")}>
                        <Input
                          value={form.title}
                          disabled={form.drafting || form.status === "running"}
                          maxlength={GIT_TEXT_LIMITS.title}
                          onValueChange={(value) =>
                            setForm((state) => {
                              state.title = value;
                            })
                          }
                        />
                      </Field>
                      <Field label={t("explorer.gitActions.prBody")}>
                        <Textarea
                          rows={6}
                          value={form.body}
                          disabled={form.drafting || form.status === "running"}
                          maxlength={GIT_TEXT_LIMITS.body}
                          onValueChange={(value) =>
                            setForm((state) => {
                              state.body = value;
                            })
                          }
                        />
                      </Field>
                    </Show>
                    <For each={notes()}>
                      {(note) => (
                        <Alert tone={note.tone}>
                          <AlertDescription>{note.text}</AlertDescription>
                        </Alert>
                      )}
                    </For>
                  </div>
                </Match>
              </Switch>
              <Show when={form.error}>
                <Alert tone="danger">
                  <AlertDescription>{errorMessage(form.error, t("explorer.gitActions.failed"))}</AlertDescription>
                </Alert>
              </Show>
              <footer class="custom-provider-actions">
                <Show
                  when={form.status !== "done"}
                  fallback={
                    <Button type="button" variant="default" onClick={props.onClose}>
                      {t("common.close")}
                    </Button>
                  }
                >
                  <Show when={plan()?.state === "ready"}>
                    <Button
                      type="button"
                      variant="ghost"
                      disabled={form.drafting || form.status !== "ready"}
                      loading={form.drafting}
                      loadingLabel={t("explorer.gitActions.preparing")}
                      onClick={() => {
                        const current = plan();
                        if (current) void draft(current);
                      }}
                    >
                      {t("explorer.gitActions.rewrite")}
                    </Button>
                  </Show>
                  <Button type="button" variant="outline" disabled={form.status === "running"} onClick={props.onClose}>
                    {t("common.cancel")}
                  </Button>
                  <Button
                    type="submit"
                    variant="default"
                    disabled={startDisabled()}
                    loading={form.status === "running"}
                    loadingLabel={t("explorer.gitActions.running")}
                  >
                    {title()}
                  </Button>
                </Show>
              </footer>
            </form>
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function GitActionsResult(props: {
  result: ExplorerGitActionResult;
  openedInBrowser: boolean;
  port: GitActionsPort;
}): JSX.Element {
  const { t } = useText();
  const hash = () => props.result.commit.slice(0, 12);
  return (
    <div class="custom-provider-form git-actions-form">
      <Alert tone="success">
        <AlertDescription>
          {props.result.branch === null
            ? t("explorer.gitActions.committedDetached", { hash: hash() })
            : t("explorer.gitActions.committed", { hash: hash(), branch: props.result.branch })}
        </AlertDescription>
      </Alert>
      <Show when={props.result.pushed}>
        <Alert tone="success">
          <AlertDescription>
            {t(props.result.upstreamSet ? "explorer.gitActions.pushedUpstream" : "explorer.gitActions.pushed")}
          </AlertDescription>
        </Alert>
      </Show>
      <Show when={props.result.pullRequestUrl}>
        {(url) => (
          <Alert tone="success">
            <AlertDescription>
              {t("explorer.gitActions.prMade")}{" "}
              <Button type="button" variant="link" size="sm" onClick={() => void props.port.openUrl(url())}>
                <ExternalLink />
                {url()}
              </Button>
            </AlertDescription>
          </Alert>
        )}
      </Show>
      <Show when={props.result.pullRequestError}>
        {(detail) => (
          <Alert tone="warning">
            <AlertDescription>{t("explorer.gitActions.prFailed", { detail: detail() })}</AlertDescription>
          </Alert>
        )}
      </Show>
      <Show when={props.result.pullRequestUrl === null && props.result.compareUrl}>
        {(url) => (
          <Alert tone="neutral">
            <AlertDescription>
              <Show when={props.openedInBrowser}>{t("explorer.gitActions.prOpenedInBrowser")} </Show>
              <Button type="button" variant="link" size="sm" onClick={() => void props.port.openUrl(url())}>
                <ExternalLink />
                {t("explorer.gitActions.openCompare")}
              </Button>
            </AlertDescription>
          </Alert>
        )}
      </Show>
    </div>
  );
}

export function GitActionsBar(props: GitActionsBarProps): JSX.Element {
  const { t } = useText();
  const [chosen, setChosen] = createSignal<{ action: GitAction; target: GitActionTarget } | null>(null);
  const port = () => props.port ?? gitActionsPort();
  const open = (action: GitAction) => {
    const target = props.target;
    if (target) setChosen({ action, target: { ...target, paths: target.paths === null ? null : [...target.paths] } });
  };
  return (
    <>
      <Show when={props.serverId === LOCAL_SERVER_ID && props.target}>
        <fieldset class="git-actions-bar" aria-label={t("explorer.gitActions.label")}>
          <Button type="button" variant="outline" size="xs" onClick={() => open("commit")}>
            <GitCommitHorizontal />
            {t("explorer.gitActions.commit")}
          </Button>
          <Button type="button" variant="outline" size="xs" onClick={() => open("push")}>
            <Upload />
            {t("explorer.gitActions.commitPush")}
          </Button>
          <Button type="button" variant="outline" size="xs" onClick={() => open("pull-request")}>
            <GitPullRequest />
            {t("explorer.gitActions.commitPushPr")}
          </Button>
        </fieldset>
      </Show>
      <Show when={chosen()}>
        {(current) => (
          <GitActionsDialog
            action={current().action}
            serverId={props.serverId}
            scope={props.scope}
            target={current().target}
            port={port()}
            onClose={() => setChosen(null)}
          />
        )}
      </Show>
    </>
  );
}
