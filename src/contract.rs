//! recab's contract for `cargo xtask gen`: the JSON Schemas of what its commands
//! print with `--json`. No front end reads a TypeScript module of it, so none is
//! generated.

use anyhow::Result;
use tool_contract::Contract;

use crate::{
    BootOther, ChangesAnswer, CombinePlan, Combined, Comparison, Copied, CopyWhen, ErrorPayload,
    Event, Health, Kept, OtherRecorded, Prepared, SettingsRequests, SettingsSaved, Started, Status,
    UpdateLine, VerifiedInstallation,
};

pub fn export() -> Result<Contract> {
    let docs = concat!(env!("CARGO_MANIFEST_DIR"), "/docs");
    let mut c = Contract::new("recab", &["recab"]);
    c.schema::<Status>(docs, "status")?
        .schema::<ChangesAnswer>(docs, "changes")?
        .schema::<Copied>(docs, "copy")?
        .schema::<CopyWhen>(docs, "copy-when")?
        .schema::<CombinePlan>(docs, "combine-plan")?
        .schema::<Combined>(docs, "combine")?
        .schema::<Prepared>(docs, "other-prepare")?
        .schema::<Started>(docs, "started")?
        .schema::<Comparison>(docs, "comparison")?
        .schema::<Health>(docs, "health")?
        .schema::<VerifiedInstallation>(docs, "installation")?
        .schema::<Event>(docs, "event")?
        .schema::<ErrorPayload>(docs, "error")?
        .schema::<OtherRecorded>(docs, "other")?
        .schema::<SettingsRequests>(docs, "settings-requests")?
        .schema::<SettingsSaved>(docs, "settings-saved")?
        .schema::<UpdateLine>(docs, "update")?
        .schema::<BootOther>(docs, "boot-other")?
        .schema::<Kept>(docs, "keep")?;
    Ok(c)
}
