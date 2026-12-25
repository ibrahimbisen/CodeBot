import { HelpMenu, type HelpMenuNews } from "@codebot/ui/features/updates/HelpMenu";
import { whatsNewEntry } from "@codebot/ui/features/updates/whats-new";
import { createSignal } from "solid-js";
import { desktopAnalytics } from "../../analytics";
import { compareReleaseVersions } from "../updates/whats-new-history";
import { loadWhatsNewReleases } from "../updates/whats-new-releases";

type HelpLink = "changelog" | "guides" | "report-problem" | "feedback";

const HELP_NEWS_COUNT = 3;

export function RailHelpMenu(props: {
  version: string | null;
  onOpenWhatsNew: (version: string) => void;
  onOpenLink: (destination: HelpLink) => void;
  onOpenUrl: (url: string) => Promise<void>;
}) {
  const [news, setNews] = createSignal<readonly HelpMenuNews[]>([]);
  const openLink = (destination: HelpLink) => {
    desktopAnalytics.track("help_link_opened", { destination });
    props.onOpenLink(destination);
  };
  let loadingNews = false;

  async function loadNews() {
    if (loadingNews || news().length > 0) return;
    loadingNews = true;
    try {
      const version = props.version;
      const releases = await loadWhatsNewReleases(AbortSignal.timeout(10_000));
      setNews(
        releases
          .filter((release) => !version || compareReleaseVersions(release.version, version) <= 0)
          .sort((a, b) => compareReleaseVersions(b.version, a.version))
          .flatMap((release) => {
            const note = release.groups[0]?.items[0];
            return note
              ? [{ version: release.version, headline: whatsNewEntry(note).headline, date: release.date }]
              : [];
          })
          .slice(0, HELP_NEWS_COUNT),
      );
    } catch {
    } finally {
      loadingNews = false;
    }
  }

  return (
    <HelpMenu
      news={news()}
      triggerClass="window-rail-button"
      onOpen={() => void loadNews()}
      onOpenWhatsNew={props.onOpenWhatsNew}
      onOpenChangelog={() => openLink("changelog")}
      onOpenGuides={() => openLink("guides")}
      onReportProblem={() => openLink("report-problem")}
      onSendFeedback={() => openLink("feedback")}
    />
  );
}
