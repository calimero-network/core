//! A release's recipes: signed YAML files read from its `.mpk` and listed as written. They are
//! never compiled or resolved, so one may name a module that is not installed. The listing is
//! written once at install and read from there.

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

fn hash_of(source: &str) -> String {
    hex::encode(calimero_identity::sha256(source.as_bytes()))
}

/// The blob a release's listing is kept under: derived from its `.mpk` hash.
pub(super) fn key(mpk_hash: &str) -> String {
    hex::encode(calimero_identity::sha256(
        format!("calimero.recipes.v1\0{mpk_hash}").as_bytes(),
    ))
}

/// The recipes of a verified `.mpk` by name, each source checked to be text.
fn listed(recipes: Vec<(String, Arc<[u8]>)>) -> Result<ReleaseRecipes, ApiError> {
    let by_name = recipes
        .into_iter()
        .map(|(path, bytes)| {
            let name = name_of(&path)
                .ok_or_else(|| ApiError::bad_request("BAD_PACKAGE", "a recipe path is invalid"))?;
            let source = String::from_utf8(bytes.to_vec()).map_err(|_| {
                ApiError::bad_request("BAD_PACKAGE", &format!("recipe {path} is not UTF-8 text"))
            })?;
            Ok((
                name.to_owned(),
                ReleaseRecipe {
                    hash: hash_of(&source),
                    source,
                },
            ))
        })
        .collect::<Result<_, ApiError>>()?;
    Ok(ReleaseRecipes(by_name))
}

/// What install keeps for a release: its recipes as the JSON a request answers, `{}` for none.
pub(super) fn listing(recipes: Vec<(String, Arc<[u8]>)>) -> Result<Vec<u8>, ApiError> {
    serde_json::to_vec(&listed(recipes)?).map_err(|e| ApiError::internal(&e.to_string()))
}

impl ReleaseRecipes {
    /// Whether every recipe's hash is its source's: a kept listing that is not is read again.
    fn consistent(&self) -> bool {
        self.0.values().all(|r| r.hash == hash_of(&r.source))
    }
}

impl Node {
    /// The recipes `v` of `package` ships: as install kept them, else (a release installed
    /// before they were kept, or a node that lost the blob) from its verified `.mpk`, kept again.
    pub async fn release_recipes(
        &self,
        package: &str,
        v: &PackageVersion,
    ) -> Result<ReleaseRecipes, ApiError> {
        let key = key(&v.mpk);
        let kept = self
            .engine
            .get_blob(&key)
            .map_err(|e| ApiError::internal(&e.to_string()))?
            .and_then(|b| serde_json::from_slice::<ReleaseRecipes>(&b).ok())
            .filter(ReleaseRecipes::consistent);
        if let Some(kept) = kept {
            return Ok(kept);
        }
        let mpk = self.release_mpk(package, v).await?;
        let (_bundle, _services, files) = super::verify(mpk).await?;
        let found = listed(files)?;
        let bytes = serde_json::to_vec(&found).map_err(|e| ApiError::internal(&e.to_string()))?;
        self.disk()
            .put_blob(&key, &bytes)
            .map_err(|e| ApiError::internal(&e.to_string()))?;
        Ok(found)
    }
}
