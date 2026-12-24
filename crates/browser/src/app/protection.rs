use super::secret::web_origin;
use super::text::{AppError, AppResult};
use super::{AppTab, BrowserApp, State, lock};
use crate::profiles::browser_tab_partition;
use serde_json::json;
use std::collections::HashSet;

pub(super) const AGENT_CODE_CARD_FILL: &str = "Card fill is unavailable while a script from evaluate can still run in this page or in another open page of this site. First close or navigate each other tab of this site, also a popup or opener tab where you did not run evaluate. A tab of another chat or agent can also block the fill, and list_tabs does not show it: when no other tab of this site is in list_tabs, ask the user to close the other tabs of this site. Then reload this page with navigate direction=reload, not with evaluate or by opening its address again, take a fresh snapshot, and call fill_card again, or use request_takeover.";
pub(super) const VIEW_CHANGED: &str = "Authentication changed the browser view. Open a new view to continue.";
pub(super) const CONNECTED_SAME_SITE: &str = "Secure input is unavailable while a connected popup or opener tab shows the same site. Use takeover.";

fn site(address: &str) -> Option<String> {
    let url = url::Url::parse(address).ok()?;
    let host = url.host()?.to_string();
    if !matches!(url.host(), Some(url::Host::Domain(_))) {
        return Some(host);
    }
    let labels: Vec<&str> = host.split('.').collect();
    Some(labels[labels.len().saturating_sub(2)..].join("."))
}

fn partition(tab: &AppTab) -> Option<String> {
    BrowserApp::tab_session(tab).map(|session| browser_tab_partition(&session))
}

impl State {
    pub(super) fn connected(&self, tab_id: &str) -> Vec<&AppTab> {
        let mut found: Vec<&AppTab> = self.tab(tab_id).into_iter().collect();
        let mut next = 0;
        while let Some(current) = found.get(next).copied() {
            next += 1;
            for candidate in &self.tabs {
                let linked = candidate.opener_tab_id.as_ref() == Some(&current.id) || current.opener_tab_id.as_ref() == Some(&candidate.id);
                if linked && !found.iter().any(|known| known.id == candidate.id) {
                    found.push(candidate);
                }
            }
        }
        found
    }

    fn agent_code_reaches(&self, tab: &AppTab, origins: &[String]) -> bool {
        let session = partition(tab);
        origins.iter().any(|origin| {
            tab.worker_exposed.contains(origin) || self.tabs.iter().any(|other| other.scripted.contains(origin) && partition(other) == session)
        })
    }

    pub(super) fn end_agent_code(&mut self, tab_id: &str) {
        let Some(tab) = self.tab_mut(tab_id) else { return };
        tab.worker_exposed.clear();
        let scripted = std::mem::take(&mut tab.scripted);
        if scripted.is_empty() {
            return;
        }
        let session = partition(tab);
        let connected: HashSet<String> = self.connected(tab_id).iter().map(|tab| tab.id.clone()).collect();
        for other in self.tabs.iter_mut().filter(|other| other.id != tab_id && partition(other) == session) {
            let Some(origin) = web_origin(&other.current_url()).filter(|origin| scripted.contains(origin)) else { continue };
            if connected.contains(&other.id) {
                other.scripted.insert(origin);
            } else {
                other.worker_exposed.insert(origin);
            }
        }
    }
}

impl BrowserApp {
    pub(super) fn note_agent_code(&self, tab_id: &str, address: Option<&str>) {
        let mut s = lock(&self.state);
        let Some(tab) = s.tab_mut(tab_id) else { return };
        let Some(origin) = web_origin(address.unwrap_or(&tab.current_url())) else { return };
        tab.scripted.insert(origin.clone());
        lock(&self.agent_code_origins).entry(partition(tab)).or_default().insert(origin);
    }

    pub(super) fn agent_code_reaches(&self, tab_id: &str, origins: &[String]) -> bool {
        let s = lock(&self.state);
        s.tab(tab_id).is_none_or(|tab| s.agent_code_reaches(tab, origins))
    }

    pub(super) async fn agent_code_can_read(&self, tab_id: &str, host_id: &str, origins: &[String], served_by_worker: bool) -> bool {
        if self.agent_code_reaches(tab_id, origins) {
            return true;
        }
        let (session, open_elsewhere) = {
            let s = lock(&self.state);
            let Some(tab) = s.tab(tab_id) else { return true };
            let session = partition(tab);
            let others = s.tabs.iter().filter(|other| other.id != tab_id && partition(other) == session);
            let open: HashSet<String> = others.filter_map(|other| web_origin(&other.current_url())).collect();
            (session, open)
        };
        let known = |origin: &&String| lock(&self.agent_code_origins).get(&session).is_some_and(|set| set.contains(*origin));
        let dirty: Vec<&String> = origins.iter().filter(known).collect();
        let cleared: Vec<&String> = dirty.iter().copied().filter(|origin| served_by_worker || !open_elsewhere.contains(*origin)).collect();
        for origin in &cleared {
            if !self.clear_page_workers(host_id, origin).await {
                return true;
            }
        }
        if self.agent_code_reaches(tab_id, origins) {
            return true;
        }
        if served_by_worker && !dirty.is_empty() {
            if let Some(tab) = lock(&self.state).tab_mut(tab_id) {
                tab.worker_exposed.extend(dirty.into_iter().cloned());
            }
            return true;
        }
        if let Some(set) = lock(&self.agent_code_origins).get_mut(&session) {
            set.retain(|origin| !cleared.contains(&origin));
        }
        false
    }

    async fn clear_page_workers(&self, host_id: &str, origin: &str) -> bool {
        let Ok(page) = self.hosts.of_tab(host_id).tab_raw(host_id).await else { return false };
        let params = json!({ "origin": origin, "storageTypes": "service_workers,cache_storage" });
        match page.cdp().send("Storage.clearDataForOrigin", params, Some(page.session())).await {
            Ok(_) => true,
            Err(error) => {
                self.shell.log("clear site workers", &error.to_string());
                false
            }
        }
    }

    pub(super) fn require_no_secret_document(&self, tab_id: &str, action: &str) -> AppResult<()> {
        let s = lock(&self.state);
        if s.connected(tab_id).iter().any(|tab| tab.secret_document || tab.filled_card) {
            return Err(AppError::new(format!(
                "{action} is unavailable while a page that received a secret is open. Use snapshots and actions until it navigates."
            )));
        }
        Ok(())
    }

    pub(super) fn require_no_shown_secret(&self, tab_id: &str, action: &str) -> AppResult<()> {
        let s = lock(&self.state);
        let Some(tab) = s.tab(tab_id) else { return Ok(()) };
        if tab.filled_card {
            return Err(AppError::new(format!("{action} is unavailable while the page shows a filled card. Use snapshots until it navigates.")));
        }
        if tab.secret_shown {
            return Err(AppError::new(format!(
                "{action} is unavailable while the page can show a password or code that CodeBot typed. Use snapshots until it navigates."
            )));
        }
        Ok(())
    }

    pub(super) fn require_isolated(&self, tab_id: &str, origin: &str) -> AppResult<()> {
        let s = lock(&self.state);
        let wanted = site(origin);
        let same_site = |tab: &&AppTab| tab.scripted.iter().any(|scripted| site(scripted) == wanted);
        if s.connected(tab_id).into_iter().filter(|tab| tab.id != tab_id).any(|tab| same_site(&tab)) {
            return Err(AppError::new(CONNECTED_SAME_SITE));
        }
        Ok(())
    }

    pub(super) fn remote_frame(&self, frame: &crate::host::PaneFrame) {
        if !self.hides_page(&frame.tab_id) {
            self.remote.frame(frame);
        }
    }

    pub(super) fn hides_page(&self, host_id: &str) -> bool {
        lock(&self.state).by_host(host_id).is_some_and(AppTab::hides_agent_text)
    }
}

#[cfg(test)]
mod tests {
    use super::super::ViewTarget;
    use super::*;

    fn tab(id: &str, address: &str, opener: Option<&str>) -> AppTab {
        let mut tab = AppTab::new(id.into(), address.into(), Some("t".into()), Some("a".into()));
        tab.opener_tab_id = opener.map(str::to_string);
        tab
    }

    fn state(tabs: Vec<AppTab>) -> State {
        State {
            tabs,
            active: None,
            visible: false,
            bounds: None,
            target: ViewTarget::Main,
            shown: None,
            user_control: Default::default(),
            takeover: Default::default(),
            teach: Default::default(),
            write_path: Default::default(),
            crashes: vec![],
            destroying: false,
        }
    }

    fn ids(tabs: Vec<&AppTab>) -> Vec<&str> {
        tabs.into_iter().map(|tab| tab.id.as_str()).collect()
    }

    #[test]
    fn a_site_is_the_last_two_labels_or_the_ip_address() {
        assert_eq!(site("https://login.example.com/a").as_deref(), Some("example.com"));
        assert_eq!(site("http://localhost:8080").as_deref(), Some("localhost"));
        assert_eq!(site("http://127.0.0.1:8080").as_deref(), Some("127.0.0.1"));
        assert_eq!(site("about:blank"), None);
    }

    #[test]
    fn popups_and_openers_are_connected() {
        let s = state(vec![
            tab("opener", "https://a.test/", None),
            tab("popup", "https://b.test/", Some("opener")),
            tab("second", "https://c.test/", Some("popup")),
            tab("other", "https://a.test/", None),
        ]);
        assert_eq!(ids(s.connected("popup")), ["popup", "opener", "second"]);
        assert_eq!(ids(s.connected("other")), ["other"]);
    }

    #[test]
    fn agent_code_reaches_every_page_of_its_site_until_its_document_ends() {
        let origin = vec!["https://a.test".to_string()];
        let mut s = state(vec![
            tab("scripted", "https://a.test/one", None),
            tab("popup", "https://a.test/two", Some("scripted")),
            tab("other", "https://a.test/three", None),
        ]);
        assert!(!s.agent_code_reaches(&s.tabs[2], &origin));
        s.tabs[0].scripted.insert(origin[0].clone());
        assert!(s.agent_code_reaches(&s.tabs[2], &origin));
        s.end_agent_code("scripted");
        assert!(s.tabs[0].scripted.is_empty());
        assert!(s.tabs[1].scripted.contains(&origin[0]));
        assert!(s.tabs[2].worker_exposed.contains(&origin[0]));
        s.tabs[1].requested_url = "https://b.test/".into();
        for id in ["popup", "scripted", "other"] {
            s.end_agent_code(id);
        }
        assert!(!s.agent_code_reaches(&s.tabs[0], &origin));
        assert!(!s.agent_code_reaches(&s.tabs[2], &origin));
    }
}
