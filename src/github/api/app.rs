use serde::Deserialize;

use crate::github::api::pr::User;
use crate::github::api::{ApiError, AuthJwt, GitHub, ResponseExt};

#[derive(Debug, Clone, Deserialize)]
pub struct ApplicationId {
    pub id: u64,
}

#[derive(Debug, Deserialize)]
pub struct Application {
    pub id: u64,
    pub slug: String,
}

impl Application {
    pub fn is_user(&self, user: &User) -> bool {
        user.login.strip_suffix("[bot]") == Some(&self.slug)
    }
}

impl GitHub<AuthJwt> {
    pub async fn get_authenticated_application(&self) -> Result<Application, ApiError> {
        self.get("app").send().await?.parse_json().await
    }
}
