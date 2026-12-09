//! The compute fixture's next release: its job delivery method renamed from `onDelivered` to
//! `onFiles`, so a test sees deliveries pending across the upgrade reach it. State fields are
//! keyed by name, so it keeps only the two the method and its view use.
use calimero_sdk::blob::BlobRef;
use calimero_sdk::compute;
use calimero_sdk::prelude::*;

#[app::state(version = 1)]
pub struct Compute {
    kept: UnorderedMap<String, BlobRef>,
    deliveries: UnorderedMap<String, String>,
}

#[app::logic]
impl Compute {
    #[app::init]
    pub fn init() -> app::Result<Self> {
        Ok(Self::load())
    }

    /// Keeps a job's delivered file and records what its delivery said, and that `onFiles` got it.
    #[app::job_delivery]
    pub fn on_files(&mut self, delivery: compute::JobDelivery) -> app::Result<()> {
        if delivery.end.is_some() {
            return Ok(());
        }
        let files = calimero_sdk::files::received();
        for id in &files {
            self.kept.insert(&id.to_string(), id)?;
        }
        let text = serde_json::json!({
            "method": "onFiles",
            "name": delivery.name,
            "files": files.iter().map(ToString::to_string).collect::<Vec<_>>(),
        });
        let key = format!("{}:{}", delivery.job, delivery.index);
        self.deliveries.insert(&key, &text.to_string())?;
        Ok(())
    }

    /// What delivery `index` of job `job` said, once it reached the app.
    #[app::view]
    pub fn delivery(&self, job: String, index: u32) -> app::Result<Option<String>> {
        Ok(self.deliveries.get(&format!("{job}:{index}"))?)
    }
}
