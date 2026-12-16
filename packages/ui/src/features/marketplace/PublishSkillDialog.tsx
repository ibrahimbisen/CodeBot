import {
  SKILL_CATEGORIES,
  type SkillCategory,
  type SkillPackagePreview,
  type SkillSubmission,
} from "@codebot/contracts/ipc";
import { Button, Checkbox, Dialog, Heading, IconButton, NativeSelect, Text, toast, Upload, X } from "@codebot/ui";
import { useText } from "@codebot/ui/text";
import { createSignal, createUniqueId, For, onSettled, Show } from "solid-js";
import { CATEGORY_LABELS } from "./marketplace-listing";
import type { SkillPublishing } from "./marketplace-model";

type Pending = "choose" | "publish" | "list" | null;

/** The button of the Skills page and the dialog that shares a skill with the people of the account service. */
export function PublishSkill(props: { publishing: SkillPublishing | undefined }) {
  const { t } = useText();
  const [open, setOpen] = createSignal(false);
  return (
    <Show when={props.publishing}>
      {(publishing) => (
        <>
          <Button type="button" size="sm" variant="outline" onClick={() => setOpen(true)}>
            <Upload aria-hidden="true" />
            {t("marketplace.publish.open")}
          </Button>
          <Show when={open()}>
            <PublishDialog publishing={publishing()} onClose={() => setOpen(false)} />
          </Show>
        </>
      )}
    </Show>
  );
}

function PublishDialog(props: { publishing: SkillPublishing; onClose: () => void }) {
  const { t, format, errorMessage } = useText();
  const categoryId = createUniqueId();
  const photoId = createUniqueId();
  const [pending, setPending] = createSignal<Pending>(null);
  const [preview, setPreview] = createSignal<SkillPackagePreview | null>(null);
  const [category, setCategory] = createSignal<SkillCategory>("productivity");
  const [showPhoto, setShowPhoto] = createSignal(false);
  const [mine, setMine] = createSignal<readonly SkillSubmission[]>([]);
  const [mineFailed, setMineFailed] = createSignal(false);
  const [removing, setRemoving] = createSignal<string | null>(null);

  async function readMine(): Promise<void> {
    setPending((now) => now ?? "list");
    try {
      setMine(await props.publishing.listMine());
      setMineFailed(false);
    } catch {
      setMineFailed(true);
    } finally {
      setPending((now) => (now === "list" ? null : now));
    }
  }
  onSettled(() => void readMine());

  async function choose(): Promise<void> {
    if (pending()) return;
    setPending("choose");
    try {
      setPreview(await props.publishing.choosePackage());
    } catch (error) {
      toast.error(errorMessage(error, t("marketplace.publish.chooseFailed")));
    } finally {
      setPending(null);
    }
  }

  async function publish(): Promise<void> {
    const chosen = preview();
    if (!chosen || pending()) return;
    setPending("publish");
    try {
      await props.publishing.submit({
        draftId: chosen.draftId,
        category: category(),
        icon: null,
        showCreatorAvatar: showPhoto(),
      });
      toast.success(t("marketplace.publish.shared", { name: chosen.name }));
      setPreview(null);
      await readMine();
    } catch (error) {
      toast.error(errorMessage(error, t("marketplace.publish.failed")));
    } finally {
      setPending((now) => (now === "publish" ? null : now));
    }
  }

  async function unpublish(item: SkillSubmission): Promise<void> {
    if (pending()) return;
    setPending("publish");
    try {
      await props.publishing.unpublish(item.skillId);
      toast.success(t("marketplace.publish.unpublished", { name: item.name }));
      setRemoving(null);
      await readMine();
    } catch (error) {
      toast.error(errorMessage(error, t("marketplace.publish.unpublishFailed")));
    } finally {
      setPending((now) => (now === "publish" ? null : now));
    }
  }

  // One row for each skill, not for each version: the newest version first.
  const skills = () => {
    const seen = new Set<string>();
    const first: SkillSubmission[] = [];
    for (const item of mine()) {
      if (seen.has(item.skillId)) continue;
      seen.add(item.skillId);
      first.push(item);
    }
    return first;
  };

  return (
    <Dialog.Root
      open
      onOpenChange={(open) => {
        if (!open) props.onClose();
      }}
    >
      <Dialog.Portal>
        <Dialog.Overlay class="integration-dialog-backdrop" />
        <Dialog.Content
          class="integration-wizard integration-wizard-dialog"
          as="section"
          aria-busy={pending() ? "true" : undefined}
        >
          <header class="marketplace-skill-dialog-head">
            <Dialog.Title as="h2" class="ui-heading" data-size="md" data-tone="primary">
              {preview() ? t("marketplace.publish.confirmTitle") : t("marketplace.publish.title")}
            </Dialog.Title>
            <IconButton label={t("common.close")} variant="ghost" onClick={props.onClose}>
              <X />
            </IconButton>
          </header>
          <Show
            when={preview()}
            fallback={
              <div class="integration-wizard-form">
                <div class="integration-wizard-body marketplace-publish-body">
                  <Text as="p" variant="body-sm" tone="muted">
                    {t("marketplace.publish.chooseHint")}
                  </Text>
                  <div>
                    <Button
                      type="button"
                      variant="default"
                      disabled={pending() === "choose"}
                      onClick={() => void choose()}
                    >
                      {pending() === "choose" ? t("marketplace.publish.choosing") : t("marketplace.publish.choose")}
                    </Button>
                  </div>
                  <Heading as="h3" size="sm">
                    {t("marketplace.publish.mine")}
                  </Heading>
                  <Show when={mineFailed()}>
                    <Text as="p" variant="body-sm" tone="muted" role="status">
                      {t("marketplace.publish.mineFailed")}
                    </Text>
                  </Show>
                  <Show when={!mineFailed() && pending() !== "list" && skills().length === 0}>
                    <Text as="p" variant="body-sm" tone="muted">
                      {t("marketplace.publish.mineNone")}
                    </Text>
                  </Show>
                  <ul class="marketplace-publish-list">
                    <For each={skills()} keyed={(item) => item.skillId}>
                      {(item) => (
                        <li class="marketplace-publish-row">
                          <Text as="span" variant="body-sm">
                            {item().name}
                          </Text>
                          <Show
                            when={removing() === item().skillId}
                            fallback={
                              <Button
                                type="button"
                                size="sm"
                                variant="ghost"
                                aria-label={t("marketplace.publish.unpublishName", { name: item().name })}
                                disabled={pending() !== null}
                                onClick={() => setRemoving(item().skillId)}
                              >
                                {t("marketplace.publish.unpublish")}
                              </Button>
                            }
                          >
                            <Text as="span" variant="caption" tone="muted">
                              {t("marketplace.publish.unpublishConfirm", { name: item().name })}
                            </Text>
                            <Button type="button" size="sm" variant="ghost" onClick={() => setRemoving(null)}>
                              {t("common.cancel")}
                            </Button>
                            <Button
                              type="button"
                              size="sm"
                              disabled={pending() !== null}
                              onClick={() => void unpublish(item())}
                            >
                              {t("marketplace.publish.unpublishYes")}
                            </Button>
                          </Show>
                        </li>
                      )}
                    </For>
                  </ul>
                </div>
              </div>
            }
          >
            {(chosen) => (
              <form
                class="integration-wizard-form"
                onSubmit={(event) => {
                  event.preventDefault();
                  void publish();
                }}
              >
                <div class="integration-wizard-body marketplace-publish-body">
                  <Text as="p" variant="body-sm">
                    {t("marketplace.publish.what", {
                      name: chosen().name,
                      count: chosen().files.length,
                      size: format.fileSize(chosen().size),
                    })}
                  </Text>
                  <Text as="p" variant="body-sm">
                    {t("marketplace.publish.who")}
                  </Text>
                  <Text as="p" variant="body-sm">
                    {t("marketplace.publish.author")}
                  </Text>
                  <Text as="p" variant="body-sm">
                    {t("marketplace.publish.community")}
                  </Text>
                  <Text as="p" variant="body-sm">
                    {t("marketplace.publish.secrets")}
                  </Text>
                  <Text as="p" variant="body-sm" tone="muted">
                    {t("marketplace.publish.remove")}
                  </Text>
                  <div class="marketplace-publish-field">
                    <label for={categoryId} class="marketplace-publish-label">
                      {t("marketplace.publish.category")}
                    </label>
                    <NativeSelect
                      id={categoryId}
                      value={category()}
                      onChange={(event) => {
                        const next = SKILL_CATEGORIES.find((one) => one === event.currentTarget.value);
                        if (next) setCategory(next);
                      }}
                    >
                      <For each={SKILL_CATEGORIES}>
                        {(one) => <option value={one}>{t(CATEGORY_LABELS[one])}</option>}
                      </For>
                    </NativeSelect>
                  </div>
                  <label class="marketplace-skill-picker-row" for={photoId}>
                    <Checkbox
                      id={photoId}
                      checked={showPhoto()}
                      onChange={(event) => setShowPhoto(event.currentTarget.checked)}
                    />
                    <span class="marketplace-skill-picker-name">{t("marketplace.publish.showPhoto")}</span>
                  </label>
                </div>
                <div class="integration-wizard-foot">
                  <Button
                    type="button"
                    variant="ghost"
                    disabled={pending() === "publish"}
                    onClick={() => setPreview(null)}
                  >
                    {t("marketplace.publish.back")}
                  </Button>
                  <Button type="submit" disabled={pending() === "publish"}>
                    {pending() === "publish" ? t("marketplace.publish.sharing") : t("marketplace.publish.confirm")}
                  </Button>
                </div>
              </form>
            )}
          </Show>
        </Dialog.Content>
      </Dialog.Portal>
    </Dialog.Root>
  );
}
