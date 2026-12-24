import { Spinner } from "@codebot/ui";
import { useText } from "@codebot/ui/text";

export function WindowPageLoading() {
  const { t } = useText();
  return (
    <div class="window-page-loading">
      <Spinner size="lg" label={t("common.loading")} />
    </div>
  );
}
