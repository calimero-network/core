//! A release's recipes: signed YAML files read from its `.mpk` and listed as written. They are
//! never compiled or resolved, so one may name a module that is not installed.

use std::collections::BTreeMap;
use std::sync::Arc;

use calimero_bundle::{RECIPES_DIR, RECIPE_EXTENSION};
use serde::{Deserialize, Serialize};

use crate::error::ApiError;
use crate::node::Node;
use crate::system::PackageVersion;

/// `GET /packages/{package}/{version}/recipes`: the release's recipes by name.
#[derive(Debug, Serialize, Deserialize)]
#[serde(transparent)]
pub struct ReleaseRecipes(BTreeMap<String, ReleaseRecipe>);

/// A recipe: the SHA-256 of its source (lowercase hex) and the source.
#[derive(Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ReleaseRecipe {
    hash: String,
    source: String,
}

/// A recipe's name: its path without the directory and extension.
fn name_of(path: &str) -> Option<&str> {
    path.strip_prefix(RECIPES_DIR)?
        .strip_suffix(RECIPE_EXTENSION)
}

/// The recipes of a verified `.mpk` by name, each source checked to be text.
pub(super) fn listed(
    recipes: Vec<(String, Arc<[u8]>)>,
) -> Result<BTreeMap<String, ReleaseRecipe>, ApiError> {
    recipes
        .into_iter()
        .map(|(path, bytes)| {
            let name = name_of(&path)
                .ok_or_else(|| ApiError::bad_request("BAD_PACKAGE", "a recipe path is invalid"))?;
            let source = String::from_utf8(bytes.to_vec()).map_err(|_| {
                ApiError::bad_request("BAD_PACKAGE", &format!("recipe {path} is not UTF-8 text"))
            })?;
            let hash = hex::encode(calimero_identity::sha256(source.as_bytes()));
            Ok((name.to_owned(), ReleaseRecipe { hash, source }))
        })
        .collect()
}

impl Node {
    /// The recipes `v` of `package` ships, fetched and verified again from its release.
    pub async fn release_recipes(
        &self,
        package: &str,
        v: &PackageVersion,
    ) -> Result<ReleaseRecipes, ApiError> {
        let mpk = self.release_mpk(package, v).await?;
        Ok(ReleaseRecipes(listed(super::verify_recipes(mpk).await?)?))
    }
}
