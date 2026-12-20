use tui_dispatch::{
    debug::{DebugLayer, DebugSection, DebugState},
    Runtime,
};

use crate::{
    state::{Action, Effect, Screen, State},
    ui::Host,
};

pub(crate) fn attach(
    runtime: Runtime<State, Action, Effect>,
    host: &Host,
) -> Runtime<State, Action, Effect> {
    runtime.with_debug(
        DebugLayer::simple()
            .with_component_host(host)
            .with_state_snapshots::<State>(),
    )
}

impl DebugState for State {
    fn debug_sections(&self) -> Vec<DebugSection> {
        let mut view = DebugSection::new("Browser")
            .entry("Screen", self.screen.name())
            .entry("Draft", &self.draft)
            .entry("Query", &self.query)
            .entry("Page", format!("{} of {}", self.page, self.pages))
            .entry("Selection", self.selected.as_deref().unwrap_or("None"));
        if let Screen::Details { package, scroll } = &self.screen {
            view = view
                .entry("Open crate", &package.name)
                .entry("Detail scroll", scroll.to_string());
        }

        let mut search = DebugSection::new("Search")
            .entry("Cached rows", self.items().len().to_string())
            .entry(
                "Pending request",
                self.results
                    .pending_request()
                    .map_or_else(|| "None".into(), |id| format!("{id:?}")),
            );
        if let Some(error) = self.results.error() {
            search = search.entry("Error", error);
        }

        vec![view, search]
    }
}
