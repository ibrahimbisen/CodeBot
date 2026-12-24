import { Button, Copy, Dialog, Download, IconButton, Text, toast, X } from "@codebot/ui";
import { createSignal, onCleanup, Show, untrack } from "solid-js";
import { saveFile } from "../../save-file";
import { useText } from "../../text";

export function blobDataUrl(blob: Blob): Promise<string> {
  return new Promise((resolve, reject) => {
    const reader = new FileReader();
    reader.onload = () => resolve(String(reader.result));
    reader.onerror = () => reject(reader.error);
    reader.readAsDataURL(blob);
  });
}

export function ProfileShareDialog(props: {
  open: boolean;
  onOpenChange: (open: boolean) => void;
  createImage: () => Promise<Blob>;
}) {
  return (
    <Dialog.Root open={props.open} onOpenChange={props.onOpenChange}>
      <Dialog.Portal>
        <Dialog.Overlay class="ui-confirm-dialog-overlay">
          <Dialog.Content as="section" class="ui-dialog-content profile-dialog">
            <ProfileShareContent createImage={props.createImage} onClose={() => props.onOpenChange(false)} />
          </Dialog.Content>
        </Dialog.Overlay>
      </Dialog.Portal>
    </Dialog.Root>
  );
}

function ProfileShareContent(props: { createImage: () => Promise<Blob>; onClose: () => void }) {
  const { t, errorMessage } = useText();
  const [image, setImage] = createSignal<{ blob: Blob; url: string } | null>(null);
  const [error, setError] = createSignal<string | null>(null);
  let disposed = false;
  onCleanup(() => {
    disposed = true;
  });

  void untrack(() => props.createImage())
    .then(async (blob) => {
      const url = await blobDataUrl(blob);
      if (!disposed) setImage({ blob, url });
    })
    .catch((cause: unknown) => {
      if (!disposed) setError(errorMessage(cause, t("settings.profile.share.createFailed")));
    });

  async function copy(blob: Blob) {
    try {
      await navigator.clipboard.write([new ClipboardItem({ [blob.type]: blob })]);
      toast.success(t("settings.profile.share.copied"));
    } catch (cause) {
      toast.error(errorMessage(cause, t("settings.profile.share.copyFailed")));
    }
  }

  async function save(blob: Blob) {
    try {
      await saveFile(blob, t("settings.profile.share.fileName"));
    } catch (cause) {
      toast.error(errorMessage(cause, t("settings.profile.share.saveFailed")));
    }
  }

  return (
    <>
      <header class="profile-dialog-header">
        <Dialog.Title as="h2" class="profile-dialog-title">
          {t("settings.profile.share.title")}
        </Dialog.Title>
        <IconButton label={t("common.close")} variant="ghost" onClick={props.onClose}>
          <X />
        </IconButton>
      </header>
      <Show
        when={image()}
        fallback={
          <div class="profile-share-placeholder">
            <Show
              when={error()}
              fallback={
                <Text tone="muted" role="status">
                  {t("settings.profile.activity.loading")}
                </Text>
              }
            >
              {(message) => (
                <Text role="alert" class="settings-modal-error">
                  {message()}
                </Text>
              )}
            </Show>
          </div>
        }
      >
        {(current) => (
          <img class="profile-share-image" src={current().url} alt={t("settings.profile.share.imageAlt")} />
        )}
      </Show>
      <footer class="profile-dialog-footer">
        <Button
          variant="outline"
          disabled={!image()}
          onClick={() => {
            const current = image();
            if (current) void copy(current.blob);
          }}
        >
          <Copy size={16} aria-hidden="true" />
          {t("settings.profile.share.copy")}
        </Button>
        <Button
          disabled={!image()}
          onClick={() => {
            const current = image();
            if (current) void save(current.blob);
          }}
        >
          <Download size={16} aria-hidden="true" />
          {t("settings.profile.share.save")}
        </Button>
      </footer>
    </>
  );
}
