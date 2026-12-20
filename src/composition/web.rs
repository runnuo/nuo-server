use nuo_persistence::config::Credentials;
use nuo_protocol::{SecretString, WebConfig, WebProviderAxis};

pub struct ResolvedWebConfig {
    pub runtime: nuo_protocol::WebRuntimeConfig,
    pub search_credential: nuo_protocol::WebCredentialStatus,
    pub reader_credential: nuo_protocol::WebCredentialStatus,
}

pub fn resolve_web_config(config: &WebConfig, credentials: &Credentials) -> ResolvedWebConfig {
    use nuo_protocol::{WebCredentialRequirement as Requirement, WebCredentialStatus as Status};

    fn resolve(
        axis: WebProviderAxis,
        provider_id: &str,
        requirement: Requirement,
        env_name: Option<&str>,
        credentials: &Credentials,
    ) -> (Option<SecretString>, Status) {
        if requirement == Requirement::None {
            return (None, Status::NotRequired);
        }
        if let Some(env_name) = env_name
            && let Ok(value) = std::env::var(env_name)
            && !value.trim().is_empty()
        {
            return (Some(SecretString::new(value)), Status::Environment);
        }
        if let Some(secret) = credentials.web_credential(axis, provider_id) {
            return (Some(secret.clone()), Status::Stored);
        }
        let status = match requirement {
            Requirement::Required => Status::RequiredMissing,
            Requirement::Optional => Status::OptionalMissing,
            Requirement::None => Status::NotRequired,
        };
        (None, status)
    }

    let search = config.provider.capability();
    let reader = config.reader.capability();
    let (search_credential, search_status) = search
        .as_ref()
        .map(|capability| {
            resolve(
                WebProviderAxis::Search,
                &capability.id,
                capability.credential,
                capability.default_env_var.as_deref(),
                credentials,
            )
        })
        .unwrap_or((None, Status::NotRequired));
    let (reader_credential, reader_status) = reader
        .as_ref()
        .map(|capability| {
            resolve(
                WebProviderAxis::Reader,
                &capability.id,
                capability.credential,
                capability.default_env_var.as_deref(),
                credentials,
            )
        })
        .unwrap_or((None, Status::NotRequired));

    ResolvedWebConfig {
        runtime: nuo_protocol::WebRuntimeConfig {
            behavior: config.clone(),
            search_credential,
            reader_credential,
        },
        search_credential: search_status,
        reader_credential: reader_status,
    }
}
