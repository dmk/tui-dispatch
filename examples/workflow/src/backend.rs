use std::{future::Future, sync::Arc, time::Duration};

use crate::state::{Package, Page, Reply, Request};

const PAGE_SIZE: usize = 5;

pub(crate) trait SearchBackend {
    fn search(&self, request: Request) -> impl Future<Output = Reply> + Send + 'static;
}

#[derive(Clone)]
pub(crate) struct Catalog(Arc<[Package]>);

impl SearchBackend for Catalog {
    fn search(&self, request: Request) -> impl Future<Output = Reply> + Send + 'static {
        let catalog = self.clone();
        async move {
            tokio::time::sleep(Duration::from_millis(140)).await;
            Ok(catalog.page(&request))
        }
    }
}

impl Catalog {
    pub fn bundled() -> Result<Self, serde_json::Error> {
        serde_json::from_str::<Vec<_>>(include_str!("../catalog.json"))
            .map(|packages| Self(packages.into()))
    }

    fn page(&self, request: &Request) -> Page {
        let query = request.query.to_ascii_lowercase();
        let matches: Vec<_> = self
            .0
            .iter()
            .filter(|item| {
                item.name.contains(&query) || item.description.to_ascii_lowercase().contains(&query)
            })
            .collect();
        let pages = matches.len().div_ceil(PAGE_SIZE).max(1);
        let number = request.page.clamp(1, pages);
        let items = matches
            .into_iter()
            .skip((number - 1) * PAGE_SIZE)
            .take(PAGE_SIZE)
            .cloned()
            .collect();
        Page {
            number,
            pages,
            items,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn offline_catalog_paginates_and_includes_full_crate_records() {
        let catalog = Catalog::bundled().unwrap();
        let request = Request {
            number: 1,
            query: "TuI".into(),
            page: 1,
        };
        let first = catalog.page(&request);
        let second = catalog.page(&Request { page: 2, ..request });
        assert_eq!(first.items.len(), PAGE_SIZE);
        assert!(second.pages > 1);
        assert_eq!(second.number, 2);
        assert!(second.items.iter().all(|item| {
            !item.description.is_empty()
                && !item.license.is_empty()
                && !first.items.iter().any(|first| item.name == first.name)
        }));
        assert!(second
            .items
            .iter()
            .any(|item| { !item.features.is_empty() && !item.dependencies.is_empty() }));
    }
}
