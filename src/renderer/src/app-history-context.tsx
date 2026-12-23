import { createSignal, onSettled } from "solid-js";
import { createAppHistory, type PlaceData, type PlaceDetail } from "./app-history";
import type { WindowPage } from "./features/window/window-page-context";
import { createSimpleContext } from "./simple-context";

interface DetailRequest {
  data: PlaceData;
  nonce: number;
}

const AppHistoryContext = createSimpleContext({
  name: "AppHistory",
  init: () => {
    const history = createAppHistory();
    const [details, setDetails] = createSignal<Partial<Record<WindowPage, PlaceDetail>>>({});
    const [detailRequest, setDetailRequest] = createSignal<DetailRequest | null>(null);
    let nonce = 0;

    onSettled(history.watchScroll);

    return {
      history,
      detail: (page: WindowPage): PlaceDetail | undefined => details()[page],
      publishDetail(page: WindowPage, detail: PlaceDetail | undefined): void {
        setDetails((current) => ({ ...current, [page]: detail }));
      },
      detailRequest,
      requestDetail(data: PlaceData): void {
        setDetailRequest({ data, nonce: ++nonce });
      },
      takeDetailRequest(): void {
        setDetailRequest(null);
      },
    };
  },
});

export const AppHistoryProvider = AppHistoryContext.provider;
export const useAppHistory = AppHistoryContext.use;
