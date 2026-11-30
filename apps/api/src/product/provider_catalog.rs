use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;
use std::time::UNIX_EPOCH;

use chrono::{DateTime, SecondsFormat, Utc};
use reqwest::header::HeaderMap;
use rove_app_bootstrap::{
    ProviderAuthConfig, ProviderCatalog, ProviderCatalogError, ProviderCatalogService,
    ProviderProfileConfig, ProviderProfileId, SecretSource,
};

use super::{
    CreateProductProviderProfileRequest, ProductErrorCode, ProductProviderCredentialSource,
    ProductProviderProfile, ProductProviderProfileId, ProductProviderType,
    UpdateProductProviderProfileRequest,
};
use crate::{ApiError, ProviderProfileRequest};

/// Namespaced metadata in the existing catalog profile. Built-in wire protocols
/// read only their own known options, so this never becomes a provider request
/// parameter. Keeping it in the catalog avoids a ProductStore migration and
/// preserves one authoritative source for saved provider configuration.
pub(crate) const SELECTED_MODELS_OPTION: &str = "rove_selected_models";
const MAX_SELECTED_MODELS: usize = 128;
const MAX_SELECTED_MODELS_JSON_BYTES: usize = 32 * 1024;

pub(crate) fn list(catalog: &ProviderCatalog) -> Result<Vec<ProductProviderProfile>, ApiError> {
    catalog
        .profiles()
        .into_iter()
        .map(|profile| product_profile(catalog, &profile.id))
        .collect()
}

pub(crate) fn get(
    catalog: &ProviderCatalog,
    profile_id: &ProductProviderProfileId,
) -> Result<ProductProviderProfile, ApiError> {
    product_profile(catalog, &catalog_id(profile_id)?)
}

pub(crate) type InventoryRequestParts = (
    ProviderProfileRequest,
    Option<String>,
    Vec<String>,
    ProductProviderType,
    HeaderMap,
);

struct ProfileParts<'a> {
    label: String,
    provider_type: ProductProviderType,
    api_base: String,
    api_key_env: Option<String>,
    default_model: Option<String>,
    selected_models: Option<Vec<String>>,
    existing: Option<&'a ProviderProfileConfig>,
    credential_root: &'a Path,
}

pub(crate) fn create(
    service: &ProviderCatalogService,
    request: CreateProductProviderProfileRequest,
) -> Result<ProductProviderProfile, ApiError> {
    let id = ProductProviderProfileId::new();
    let profile_id = catalog_id(&id)?;
    let current = service.load().map_err(catalog_error)?;
    if current.profiles().len() >= super::MAX_PRODUCT_PROVIDER_PROFILES {
        return Err(invalid("provider profile limit reached"));
    }
    let expected = request
        .expected_revision
        .as_deref()
        .unwrap_or(current.revision());
    let profile = profile_from_parts(ProfileParts {
        label: request.label,
        provider_type: request.provider_type,
        api_base: request.api_base,
        api_key_env: request.api_key_env,
        default_model: request.default_model,
        selected_models: request.selected_models,
        existing: None,
        credential_root: &service.paths().root,
    })?;
    let updated = service
        .upsert_profile(expected, profile_id.clone(), profile)
        .map_err(catalog_error)?;
    product_profile(&updated, &profile_id)
}

pub(crate) fn update(
    service: &ProviderCatalogService,
    profile_id: &ProductProviderProfileId,
    request: UpdateProductProviderProfileRequest,
) -> Result<ProductProviderProfile, ApiError> {
    let profile_id = catalog_id(profile_id)?;
    let current = service.load().map_err(catalog_error)?;
    let existing = current
        .profile_config(&profile_id)
        .map_err(catalog_error)?
        .clone();
    let expected = request
        .expected_revision
        .as_deref()
        .unwrap_or(current.revision());
    let profile = profile_from_parts(ProfileParts {
        label: request.label,
        provider_type: request.provider_type,
        api_base: request.api_base,
        api_key_env: request.api_key_env,
        default_model: request.default_model,
        selected_models: request.selected_models,
        existing: Some(&existing),
        credential_root: &service.paths().root,
    })?;
    let updated = service
        .upsert_profile(expected, profile_id.clone(), profile)
        .map_err(catalog_error)?;
    product_profile(&updated, &profile_id)
}

pub(crate) fn delete(
    service: &ProviderCatalogService,
    profile_id: &ProductProviderProfileId,
    expected_revision: Option<&str>,
) -> Result<(), ApiError> {
    let profile_id = catalog_id(profile_id)?;
    let current = service.load().map_err(catalog_error)?;
    let expected = expected_revision.unwrap_or(current.revision());
    service
        .delete_profile(expected, &profile_id)
        .map_err(catalog_error)?;
    Ok(())
}

pub(crate) fn inventory_request(
    catalog: &ProviderCatalog,
    profile_id: &ProductProviderProfileId,
    credential_root: &Path,
) -> Result<InventoryRequestParts, ApiError> {
    let profile_id = catalog_id(profile_id)?;
    let profile = catalog.profile_config(&profile_id).map_err(catalog_error)?;
    let provider_type = product_provider_type(&profile.provider_type)?;
    let api_key_env = env_credential(&profile.auth);
    let headers = profile
        .resolve_http_headers(credential_root, true, &BTreeMap::new())
        .map_err(|error| invalid(format!("provider credential is unavailable: {error}")))?;
    Ok((
        ProviderProfileRequest {
            provider_type: Some(profile.provider_type.clone()),
            name: profile
                .label
                .clone()
                .unwrap_or_else(|| profile_id.to_string()),
            api_base: profile.base_url.clone(),
            api_key_env,
        },
        Some(profile.model.clone()),
        selected_models_from_profile(profile),
        provider_type,
        headers,
    ))
}

fn profile_from_parts(parts: ProfileParts<'_>) -> Result<ProviderProfileConfig, ApiError> {
    let ProfileParts {
        label,
        provider_type,
        api_base,
        api_key_env,
        default_model,
        selected_models,
        existing,
        credential_root,
    } = parts;
    let label = bounded_text("provider profile label", label)?;
    let model = bounded_text(
        "default model",
        default_model
            .or_else(|| existing.map(|profile| profile.model.clone()))
            .unwrap_or_else(|| "default".to_string()),
    )?;
    let existing_secret = existing
        .and_then(|profile| auth_secret_source(&profile.auth))
        .cloned();
    let auth = match (provider_type, api_key_env) {
        (_, None)
            if existing.is_some_and(|profile| {
                profile.provider_type == provider_type_name(provider_type)
            }) =>
        {
            existing
                .expect("the unchanged provider has existing authentication")
                .auth
                .clone()
        }
        (ProductProviderType::Fake | ProductProviderType::Ollama, None) => ProviderAuthConfig::None,
        (ProductProviderType::Fake | ProductProviderType::Ollama, Some(_)) => {
            return Err(invalid(
                "local provider profiles cannot reference an API key",
            ));
        }
        (_, Some(env))
            if existing.is_some_and(|profile| {
                profile.provider_type == provider_type_name(provider_type)
                    && matches!(profile.auth, ProviderAuthConfig::Header { .. })
            }) =>
        {
            let ProviderAuthConfig::Header { header, .. } =
                &existing.expect("existing header authentication").auth
            else {
                unreachable!()
            };
            ProviderAuthConfig::Header {
                header: header.clone(),
                secret: SecretSource::Env {
                    env: validate_env(env)?,
                },
            }
        }
        (ProductProviderType::Anthropic, Some(env)) => ProviderAuthConfig::Header {
            header: "x-api-key".to_string(),
            secret: SecretSource::Env {
                env: validate_env(env)?,
            },
        },
        (_, Some(env)) => ProviderAuthConfig::Bearer {
            secret: SecretSource::Env {
                env: validate_env(env)?,
            },
        },
        (ProductProviderType::Anthropic, None) => existing_secret
            .map(|secret| ProviderAuthConfig::Header {
                header: "x-api-key".to_string(),
                secret,
            })
            .unwrap_or(ProviderAuthConfig::None),
        (_, None) => existing_secret
            .map(|secret| ProviderAuthConfig::Bearer { secret })
            .unwrap_or(ProviderAuthConfig::None),
    };
    let mut protocol_options = existing
        .map(|profile| profile.protocol_options.clone())
        .unwrap_or_else(|| serde_json::json!({}));
    let selected = match selected_models {
        Some(models) => validate_selected_models(models)?,
        None => existing
            .map(selected_models_from_profile)
            .filter(|models| !models.is_empty())
            .unwrap_or_else(|| vec![model.clone()]),
    };
    set_selected_models(&mut protocol_options, &selected)?;
    let profile = ProviderProfileConfig {
        label: Some(label),
        provider_type: provider_type_name(provider_type).to_string(),
        base_url: if provider_type == ProductProviderType::Fake {
            String::new()
        } else {
            normalize_api_base(provider_type, &api_base)
        },
        model,
        auth,
        headers: existing
            .map(|profile| profile.headers.clone())
            .unwrap_or_default(),
        options: existing.map(|profile| profile.options).unwrap_or_default(),
        protocol_options,
    };
    profile
        .validate(credential_root, true)
        .map_err(|error| invalid(error.to_string()))?;
    Ok(profile)
}

fn auth_secret_source(auth: &ProviderAuthConfig) -> Option<&SecretSource> {
    match auth {
        ProviderAuthConfig::None => None,
        ProviderAuthConfig::Bearer { secret } | ProviderAuthConfig::Header { secret, .. } => {
            Some(secret)
        }
    }
}

/// Anthropic Messages always appends `/v1/messages`; accepting a base that
/// already ends in `/v1` must not produce `/v1/v1/messages`.
pub(crate) fn normalize_api_base(provider_type: ProductProviderType, api_base: &str) -> String {
    let base = api_base.trim().trim_end_matches('/').to_string();
    if provider_type == ProductProviderType::Anthropic {
        base.strip_suffix("/v1").map(str::to_string).unwrap_or(base)
    } else {
        base
    }
}

pub(crate) fn selected_models_from_profile(profile: &ProviderProfileConfig) -> Vec<String> {
    profile
        .protocol_options
        .get(SELECTED_MODELS_OPTION)
        .and_then(serde_json::Value::as_array)
        .map(|values| {
            values
                .iter()
                .filter_map(|value| value.as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default()
}

fn validate_selected_models(models: Vec<String>) -> Result<Vec<String>, ApiError> {
    if models.len() > MAX_SELECTED_MODELS {
        return Err(invalid("too many selected provider models"));
    }
    let mut unique = BTreeSet::new();
    let mut normalized = Vec::new();
    for model in models {
        let model = bounded_text("selected model", model)?;
        if unique.insert(model.clone()) {
            normalized.push(model);
        }
    }
    let encoded = serde_json::to_vec(&normalized)
        .map_err(|_| invalid("selected models could not be encoded"))?;
    if encoded.len() > MAX_SELECTED_MODELS_JSON_BYTES {
        return Err(invalid("selected model list is too large"));
    }
    Ok(normalized)
}

fn set_selected_models(
    protocol_options: &mut serde_json::Value,
    models: &[String],
) -> Result<(), ApiError> {
    if !protocol_options.is_object() {
        *protocol_options = serde_json::json!({});
    }
    let object = protocol_options
        .as_object_mut()
        .expect("protocol options were normalized to an object");
    if models.is_empty() {
        object.remove(SELECTED_MODELS_OPTION);
    } else {
        object.insert(
            SELECTED_MODELS_OPTION.to_string(),
            serde_json::to_value(models)
                .map_err(|_| invalid("selected models could not be encoded"))?,
        );
    }
    Ok(())
}

fn product_profile(
    catalog: &ProviderCatalog,
    profile_id: &ProviderProfileId,
) -> Result<ProductProviderProfile, ApiError> {
    let profile = catalog.profile_config(profile_id).map_err(catalog_error)?;
    let credential_source = product_credential_source(&profile.auth);
    let api_key_env = env_credential(&profile.auth);
    let modified_at = DateTime::<Utc>::from(catalog.modified_at().unwrap_or(UNIX_EPOCH))
        .to_rfc3339_opts(SecondsFormat::Millis, true);
    Ok(ProductProviderProfile {
        id: ProductProviderProfileId::from_catalog_id(profile_id.to_string())
            .map_err(ApiError::bad_request)?,
        label: profile
            .label
            .clone()
            .unwrap_or_else(|| profile_id.to_string()),
        provider_type: product_provider_type(&profile.provider_type)?,
        api_base: profile.base_url.clone(),
        api_key_env,
        credential_source,
        default_model: Some(profile.model.clone()),
        selected_models: selected_models_from_profile(profile),
        created_at: modified_at.clone(),
        updated_at: modified_at,
        catalog_revision: catalog.revision().to_string(),
    })
}

fn env_credential(auth: &ProviderAuthConfig) -> Option<String> {
    match auth {
        ProviderAuthConfig::Bearer {
            secret: SecretSource::Env { env },
        }
        | ProviderAuthConfig::Header {
            secret: SecretSource::Env { env },
            ..
        } => Some(env.clone()),
        _ => None,
    }
}

fn product_credential_source(auth: &ProviderAuthConfig) -> ProductProviderCredentialSource {
    match auth {
        ProviderAuthConfig::None => ProductProviderCredentialSource::None,
        ProviderAuthConfig::Bearer { secret } | ProviderAuthConfig::Header { secret, .. } => {
            match secret {
                SecretSource::Env { env } => {
                    ProductProviderCredentialSource::Env { name: env.clone() }
                }
                SecretSource::File { file } => ProductProviderCredentialSource::File {
                    path: file.display().to_string(),
                },
                SecretSource::Keyring { keyring } => ProductProviderCredentialSource::Keyring {
                    service: keyring.service.clone(),
                    account: keyring.account.clone(),
                },
                SecretSource::Literal(_) => ProductProviderCredentialSource::None,
            }
        }
    }
}

pub(crate) fn catalog_id(id: &ProductProviderProfileId) -> Result<ProviderProfileId, ApiError> {
    ProviderProfileId::new(id.to_string()).map_err(catalog_error)
}

pub(crate) fn product_provider_type(value: &str) -> Result<ProductProviderType, ApiError> {
    match value {
        "openai" => Ok(ProductProviderType::Openai),
        "openai-responses" => Ok(ProductProviderType::OpenaiResponses),
        "anthropic" => Ok(ProductProviderType::Anthropic),
        "ollama" => Ok(ProductProviderType::Ollama),
        "fake" => Ok(ProductProviderType::Fake),
        _ => Err(invalid("unsupported provider type")),
    }
}

pub(crate) fn provider_type_name(value: ProductProviderType) -> &'static str {
    match value {
        ProductProviderType::Openai => "openai",
        ProductProviderType::OpenaiResponses => "openai-responses",
        ProductProviderType::Anthropic => "anthropic",
        ProductProviderType::Ollama => "ollama",
        ProductProviderType::Fake => "fake",
    }
}

fn validate_env(value: String) -> Result<String, ApiError> {
    let bytes = value.as_bytes();
    if bytes.is_empty()
        || bytes.len() > 256
        || (!bytes[0].is_ascii_uppercase() && bytes[0] != b'_')
        || !bytes
            .iter()
            .all(|byte| byte.is_ascii_uppercase() || byte.is_ascii_digit() || *byte == b'_')
    {
        return Err(invalid("provider credential environment name is invalid"));
    }
    Ok(value)
}

fn bounded_text(field: &str, value: String) -> Result<String, ApiError> {
    let value = value.trim().to_string();
    if value.is_empty()
        || value.len() > super::MAX_PRODUCT_TEXT_BYTES
        || value.chars().any(char::is_control)
    {
        return Err(invalid(format!("{field} is empty, too long, or invalid")));
    }
    Ok(value)
}

fn invalid(message: impl Into<String>) -> ApiError {
    ApiError::bad_request_with_code(ProductErrorCode::ProductInvalidInput.as_str(), message)
}

pub(crate) fn catalog_error(error: ProviderCatalogError) -> ApiError {
    match error {
        ProviderCatalogError::ProfileNotFound(_) => ApiError::not_found_with_code(
            ProductErrorCode::ProductProviderProfileUnavailable.as_str(),
            error.to_string(),
        ),
        ProviderCatalogError::RevisionConflict | ProviderCatalogError::Busy => {
            ApiError::conflict_with_code(
                ProductErrorCode::ProductRevisionConflict.as_str(),
                error.to_string(),
            )
        }
        _ => invalid(error.to_string()),
    }
}

#[cfg(test)]
fn test_profile_from_parts(
    label: String,
    provider_type: ProductProviderType,
    api_base: String,
    default_model: Option<String>,
    selected_models: Option<Vec<String>>,
    existing: Option<&ProviderProfileConfig>,
    credential_root: &Path,
) -> Result<ProviderProfileConfig, ApiError> {
    profile_from_parts(ProfileParts {
        label,
        provider_type,
        api_base,
        api_key_env: None,
        default_model,
        selected_models,
        existing,
        credential_root,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use rove_app_bootstrap::{
        KeyringReference, ProviderHeaderValue, UserConfigDocument, UserConfigPaths,
        UserConfigWriter,
    };
    use rove_models::ProviderOptions;

    fn configured_profile(auth: ProviderAuthConfig) -> ProviderProfileConfig {
        ProviderProfileConfig {
            label: Some("Original".to_string()),
            provider_type: "openai".to_string(),
            base_url: "https://gateway.example.test/v1".to_string(),
            model: "original-model".to_string(),
            auth,
            headers: BTreeMap::from([(
                "x-tenant".to_string(),
                ProviderHeaderValue::File {
                    file: "credentials/tenant.txt".into(),
                },
            )]),
            options: ProviderOptions {
                max_tokens: Some(4_096),
                temperature: Some(0.2),
                ..ProviderOptions::default()
            },
            protocol_options: serde_json::json!({"prompt_cache_enabled": true}),
        }
    }

    #[test]
    fn api_catalog_round_trip_preserves_unrepresented_profile_configuration() {
        let temp = tempfile::TempDir::new().unwrap();
        let paths = UserConfigPaths::from_root(temp.path().join("user"));
        let service = ProviderCatalogService::new(paths.clone());
        let mut document = UserConfigDocument::default();
        document.provider.profiles.insert(
            "file-profile".to_string(),
            configured_profile(ProviderAuthConfig::Bearer {
                secret: SecretSource::File {
                    file: "credentials/provider.key".into(),
                },
            }),
        );
        document.provider.profiles.insert(
            "keyring-profile".to_string(),
            configured_profile(ProviderAuthConfig::Header {
                header: "x-api-key".to_string(),
                secret: SecretSource::Keyring {
                    keyring: KeyringReference {
                        service: "rove.test".to_string(),
                        account: "integration".to_string(),
                    },
                },
            }),
        );
        UserConfigWriter::new(paths)
            .update(None, &document)
            .unwrap();

        let first = service.load().unwrap();
        let first_profiles = list(&first).unwrap();
        assert!(matches!(
            first_profiles
                .iter()
                .find(|profile| profile.id.as_str() == "file-profile")
                .unwrap()
                .credential_source,
            ProductProviderCredentialSource::File { .. }
        ));
        assert!(matches!(
            first_profiles
                .iter()
                .find(|profile| profile.id.as_str() == "keyring-profile")
                .unwrap()
                .credential_source,
            ProductProviderCredentialSource::Keyring { .. }
        ));
        let stable_timestamp = first_profiles[0].updated_at.clone();
        assert_eq!(
            list(&service.load().unwrap()).unwrap()[0].updated_at,
            stable_timestamp
        );

        let file_id = ProductProviderProfileId::from_catalog_id("file-profile").unwrap();
        let updated = update(
            &service,
            &file_id,
            UpdateProductProviderProfileRequest {
                label: "Renamed".to_string(),
                provider_type: ProductProviderType::Openai,
                api_base: "https://gateway.example.test/v2".to_string(),
                api_key_env: None,
                default_model: Some("updated-model".to_string()),
                selected_models: None,
                expected_revision: Some(first.revision().to_string()),
            },
        )
        .unwrap();
        assert!(matches!(
            updated.credential_source,
            ProductProviderCredentialSource::File { .. }
        ));

        let keyring_id = ProductProviderProfileId::from_catalog_id("keyring-profile").unwrap();
        let after_file_update = service.load().unwrap();
        let keyring_updated = update(
            &service,
            &keyring_id,
            UpdateProductProviderProfileRequest {
                label: "Keyring renamed".to_string(),
                provider_type: ProductProviderType::Openai,
                api_base: "https://gateway.example.test/v1".to_string(),
                api_key_env: None,
                default_model: None,
                selected_models: None,
                expected_revision: Some(after_file_update.revision().to_string()),
            },
        )
        .unwrap();
        assert!(matches!(
            keyring_updated.credential_source,
            ProductProviderCredentialSource::Keyring { .. }
        ));

        let reloaded = service.load().unwrap();
        let preserved = reloaded
            .profile_config(&ProviderProfileId::new("file-profile").unwrap())
            .unwrap();
        assert!(matches!(
            preserved.auth,
            ProviderAuthConfig::Bearer {
                secret: SecretSource::File { .. }
            }
        ));
        assert!(matches!(
            preserved.headers.get("x-tenant"),
            Some(ProviderHeaderValue::File { .. })
        ));
        assert_eq!(preserved.options.max_tokens, Some(4_096));
        assert_eq!(preserved.options.temperature, Some(0.2));
        assert_eq!(preserved.protocol_options["prompt_cache_enabled"], true);
        let keyring_preserved = reloaded
            .profile_config(&ProviderProfileId::new("keyring-profile").unwrap())
            .unwrap();
        assert!(matches!(
            keyring_preserved.auth,
            ProviderAuthConfig::Header {
                ref header,
                secret: SecretSource::Keyring { .. }
            } if header == "x-api-key"
        ));
        assert_eq!(keyring_preserved.options.max_tokens, Some(4_096));
        assert_eq!(
            keyring_preserved.protocol_options["prompt_cache_enabled"],
            true
        );
    }

    #[test]
    fn editing_a_profile_preserves_custom_authentication_headers() {
        let temp = tempfile::TempDir::new().unwrap();
        for (provider_type, name) in [
            (ProductProviderType::Openai, "openai"),
            (ProductProviderType::Anthropic, "anthropic"),
        ] {
            let mut existing = configured_profile(ProviderAuthConfig::Header {
                header: "x-custom-key".to_string(),
                secret: SecretSource::Env {
                    env: "ROVE_TEST_CUSTOM_KEY".to_string(),
                },
            });
            existing.provider_type = name.to_string();
            let updated = test_profile_from_parts(
                "Renamed".to_string(),
                provider_type,
                existing.base_url.clone(),
                None,
                Some(vec![
                    "original-model".to_string(),
                    "another-model".to_string(),
                ]),
                Some(&existing),
                temp.path(),
            )
            .unwrap();
            assert_eq!(
                serde_json::to_value(&updated.auth).unwrap(),
                serde_json::to_value(&existing.auth).unwrap()
            );
        }
    }

    #[test]
    fn switching_auth_family_reuses_secret_with_the_correct_header_style() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("user");
        let mut anthropic = configured_profile(ProviderAuthConfig::Header {
            header: "x-api-key".to_string(),
            secret: SecretSource::Keyring {
                keyring: KeyringReference {
                    service: "rove.test".to_string(),
                    account: "switch".to_string(),
                },
            },
        });
        anthropic.provider_type = "anthropic".to_string();
        let switched = test_profile_from_parts(
            "Switched".to_string(),
            ProductProviderType::Openai,
            "https://gateway.test/v1".to_string(),
            Some("model-a".to_string()),
            None,
            Some(&anthropic),
            &root,
        )
        .unwrap();
        assert!(matches!(switched.auth, ProviderAuthConfig::Bearer { .. }));

        let switched_back = test_profile_from_parts(
            "Switched back".to_string(),
            ProductProviderType::Anthropic,
            "https://api.anthropic.com".to_string(),
            Some("model-a".to_string()),
            None,
            Some(&switched),
            &root,
        )
        .unwrap();
        match switched_back.auth {
            ProviderAuthConfig::Header { header, .. } => assert_eq!(header, "x-api-key"),
            other => panic!("unexpected auth config: {other:?}"),
        }
    }

    #[test]
    fn saving_projected_model_selection_preserves_custom_env_header_authentication() {
        let temp = tempfile::TempDir::new().unwrap();
        let paths = UserConfigPaths::from_root(temp.path().join("user"));
        let service = ProviderCatalogService::new(paths.clone());
        let mut document = UserConfigDocument::default();
        document.provider.profiles.insert(
            "custom".into(),
            configured_profile(ProviderAuthConfig::Header {
                header: "x-custom-key".into(),
                secret: SecretSource::Env {
                    env: "ROVE_TEST_CUSTOM_KEY".into(),
                },
            }),
        );
        UserConfigWriter::new(paths)
            .update(None, &document)
            .unwrap();
        let profile_id = ProductProviderProfileId::from_catalog_id("custom").unwrap();
        let projected = get(&service.load().unwrap(), &profile_id).unwrap();
        update(
            &service,
            &profile_id,
            UpdateProductProviderProfileRequest {
                label: projected.label,
                provider_type: projected.provider_type,
                api_base: projected.api_base,
                api_key_env: projected.api_key_env,
                default_model: Some("selected-model".into()),
                selected_models: Some(vec!["selected-model".into()]),
                expected_revision: Some(projected.catalog_revision),
            },
        )
        .unwrap();
        let catalog = service.load().unwrap();
        let saved = catalog
            .profile_config(&ProviderProfileId::new("custom").unwrap())
            .unwrap();
        assert!(matches!(&saved.auth, ProviderAuthConfig::Header {
            header, secret: SecretSource::Env { env },
        } if header == "x-custom-key" && env == "ROVE_TEST_CUSTOM_KEY"));
    }

    #[test]
    fn selected_models_are_saved_in_catalog_without_replacing_other_options() {
        let temp = tempfile::TempDir::new().unwrap();
        let root = temp.path().join("user");
        let existing = configured_profile(ProviderAuthConfig::None);
        let profile = test_profile_from_parts(
            "Models".to_string(),
            ProductProviderType::Openai,
            "https://gateway.test/v1".to_string(),
            Some("model-a".to_string()),
            Some(vec![
                "model-b".to_string(),
                "model-a".to_string(),
                "model-b".to_string(),
            ]),
            Some(&existing),
            &root,
        )
        .unwrap();
        assert_eq!(
            selected_models_from_profile(&profile),
            vec!["model-b".to_string(), "model-a".to_string()]
        );
        assert_eq!(profile.protocol_options["prompt_cache_enabled"], true);

        let preserved = test_profile_from_parts(
            "Models".to_string(),
            ProductProviderType::Openai,
            "https://gateway.test/v1".to_string(),
            None,
            None,
            Some(&profile),
            &root,
        )
        .unwrap();
        assert_eq!(
            selected_models_from_profile(&preserved),
            vec!["model-b", "model-a"]
        );

        let cleared = test_profile_from_parts(
            "Models".to_string(),
            ProductProviderType::Openai,
            "https://gateway.test/v1".to_string(),
            None,
            Some(Vec::new()),
            Some(&profile),
            &root,
        )
        .unwrap();
        assert!(selected_models_from_profile(&cleared).is_empty());
        assert!(
            cleared
                .protocol_options
                .get(SELECTED_MODELS_OPTION)
                .is_none()
        );
    }

    #[test]
    fn anthropic_v1_base_is_normalized_without_double_v1() {
        assert_eq!(
            normalize_api_base(
                ProductProviderType::Anthropic,
                "https://api.anthropic.com/v1/"
            ),
            "https://api.anthropic.com"
        );
        assert_eq!(
            normalize_api_base(
                ProductProviderType::Anthropic,
                "https://gateway.test/custom"
            ),
            "https://gateway.test/custom"
        );
        assert_eq!(
            normalize_api_base(ProductProviderType::Openai, "https://gateway.test/v1/"),
            "https://gateway.test/v1"
        );
    }
}
