use serde::{Deserialize, Serialize};
use tui_dispatch::{ReducerResult, RefreshableResource, ResourceRequestId};

#[derive(Clone, Debug, Deserialize, Serialize)]
pub(crate) struct Package {
    pub name: String,
    pub version: String,
    pub description: String,
    pub license: String,
    pub features: Vec<String>,
    pub dependencies: Vec<String>,
}

#[derive(Clone, Debug, Serialize)]
pub(crate) struct Page {
    pub number: usize,
    pub pages: usize,
    pub items: Vec<Package>,
}

#[derive(Clone, Debug)]
pub(crate) struct Request {
    pub number: u64,
    pub query: String,
    pub page: usize,
}

pub(crate) type Reply = Result<Page, String>;

#[derive(Debug, Serialize)]
#[serde(rename_all = "lowercase")]
pub(crate) enum Screen {
    Search,
    Results,
    Details { package: Package, scroll: u16 },
}

impl Screen {
    #[cfg(any(test, feature = "scenario", feature = "observation"))]
    pub fn name(&self) -> &'static str {
        match self {
            Self::Search => "search",
            Self::Results => "results",
            Self::Details { .. } => "details",
        }
    }
}

#[derive(Debug, Serialize)]
pub(crate) struct State {
    pub screen: Screen,
    pub palette_open: bool,
    pub draft: String,
    pub query: String,
    pub page: usize,
    pub pages: usize,
    pub selected: Option<String>,
    pub results: RefreshableResource<Page>,
    // The backend serial stays monotonic when a fresh query or page replaces the resource.
    request_number: u64,
    resource_request: Option<ResourceRequestId>,
}

impl Default for State {
    fn default() -> Self {
        Self {
            screen: Screen::Search,
            palette_open: false,
            draft: String::new(),
            query: String::new(),
            page: 1,
            pages: 1,
            selected: None,
            results: RefreshableResource::empty(),
            request_number: 0,
            resource_request: None,
        }
    }
}

impl State {
    pub fn active_request(&self) -> Option<u64> {
        self.resource_request.map(|_| self.request_number)
    }

    pub fn items(&self) -> &[Package] {
        self.results
            .data()
            .map_or(&[], |page| page.items.as_slice())
    }

    pub fn selected_index(&self) -> Option<usize> {
        let name = self.selected.as_deref()?;
        self.items().iter().position(|item| item.name == name)
    }

    pub fn can_page(&self, delta: isize) -> bool {
        matches!(self.screen, Screen::Results)
            && !self.results.is_loading()
            && self
                .page
                .checked_add_signed(delta)
                .is_some_and(|page| (1..=self.pages).contains(&page))
    }

    pub fn can_back(&self) -> bool {
        match self.screen {
            Screen::Search => !self.query.is_empty(),
            Screen::Results => self.results.is_loading(),
            Screen::Details { .. } => true,
        }
    }

    fn start(&mut self, fresh: bool) -> ReducerResult<Effect> {
        self.request_number = self
            .request_number
            .checked_add(1)
            .expect("request ID exhausted");
        if fresh {
            self.results = RefreshableResource::empty();
            self.selected = None;
        }
        self.resource_request = Some(self.results.begin());
        ReducerResult::changed().with(Effect::Search(Request {
            number: self.request_number,
            query: self.query.clone(),
            page: self.page,
        }))
    }
}

#[derive(Clone, Debug, Serialize, tui_dispatch::Action)]
pub(crate) enum Action {
    EditQuery,
    DraftChanged(String),
    Submit(String),
    ChangePage(isize),
    Refresh,
    DidSearch(u64, Reply),
    Select(usize),
    OpenDetails(String),
    ScrollDetails(u16),
    Back,
    OpenPalette,
    ClosePalette,
    Quit,
}

pub(crate) enum Effect {
    Search(Request),
    CancelSearch,
    ResetPalette,
}

pub(crate) fn reduce(state: &mut State, action: Action) -> ReducerResult<Effect> {
    use Action::*;
    match action {
        EditQuery => {
            state.palette_open = false;
            state.screen = Screen::Search;
            state.draft.clone_from(&state.query);
        }
        DraftChanged(draft) => state.draft = draft,
        Submit(query) => {
            let query = query.trim();
            if query.is_empty() {
                return ReducerResult::unchanged();
            }
            state.query = query.to_owned();
            state.draft.clone_from(&state.query);
            state.screen = Screen::Results;
            state.palette_open = false;
            state.page = 1;
            state.pages = 1;
            return state.start(true);
        }
        ChangePage(delta) if state.can_page(delta) => {
            state.palette_open = false;
            state.page = state.page.saturating_add_signed(delta);
            return state.start(true);
        }
        Refresh if matches!(state.screen, Screen::Results) => {
            state.palette_open = false;
            return state.start(false);
        }
        DidSearch(number, reply) if state.active_request() == Some(number) => {
            let request = state
                .resource_request
                .take()
                .expect("matching pending request");
            let loaded = reply.is_ok();
            state.results.complete(request, reply);
            if loaded {
                let page = state.results.data().expect("successful request has a page");
                state.page = page.number;
                state.pages = page.pages;
                if state.selected_index().is_none() {
                    state.selected = state.items().first().map(|item| item.name.clone());
                }
            }
        }
        Select(index) => {
            let Some(item) = state.items().get(index) else {
                return ReducerResult::unchanged();
            };
            if state.selected.as_ref() == Some(&item.name) {
                return ReducerResult::unchanged();
            }
            state.selected = Some(item.name.clone());
        }
        OpenDetails(name) if matches!(state.screen, Screen::Results) => {
            let Some(item) = state.items().iter().find(|item| item.name == name) else {
                return ReducerResult::unchanged();
            };
            state.screen = Screen::Details {
                package: item.clone(),
                scroll: 0,
            };
            state.selected = Some(name);
            state.palette_open = false;
        }
        ScrollDetails(offset) => {
            let Screen::Details { scroll, .. } = &mut state.screen else {
                return ReducerResult::unchanged();
            };
            *scroll = offset;
        }
        Back if state.can_back() => {
            state.palette_open = false;
            match state.screen {
                Screen::Search | Screen::Details { .. } => state.screen = Screen::Results,
                Screen::Results => {
                    state.resource_request = None;
                    state.results.cancel();
                    return ReducerResult::changed().with(Effect::CancelSearch);
                }
            }
        }
        OpenPalette if !state.palette_open => {
            state.palette_open = true;
            return ReducerResult::changed().with(Effect::ResetPalette);
        }
        ClosePalette => state.palette_open = false,
        _ => return ReducerResult::unchanged(),
    }
    ReducerResult::changed()
}
