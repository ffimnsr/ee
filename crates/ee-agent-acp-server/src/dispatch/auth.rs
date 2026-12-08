//! Authentication handlers.

use super::*;

impl<P: AgentProvider> RequestDispatcher<P> {
    /// v2 `auth/login`: the method id must have been advertised at
    /// `initialize`; the provider handles the actual login.  v1 connections
    /// fail closed with method-not-found (the v1 `authenticate` surface is a
    /// separate method).
    pub(super) async fn auth_login(&self, params: Value) -> Result<Value, RpcError> {
        if self.negotiated.get() != Some(&ProtocolVersion::V2) {
            return Err(RpcError::method_not_found());
        }
        let request: v2::LoginAuthRequest = parse_params(params)?;
        let advertised = self.provider.auth_methods();
        if !advertised.iter().any(|method| method.method_id() == &request.method_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "auth method was not advertised at initialize",
            })));
        }
        self.with_provider_timeout(self.provider.login(LoginContext {
            method_id: request.method_id.clone(),
            metadata: request.meta.clone(),
        }))
        .await?;
        to_value(v2::LoginAuthResponse::new())
    }

    /// v2 `auth/logout`: only reachable when the agent advertised auth
    /// methods (clients must not call it with an empty `authMethods` list).
    pub(super) async fn auth_logout(&self, params: Value) -> Result<Value, RpcError> {
        if self.negotiated.get() != Some(&ProtocolVersion::V2) {
            return Err(RpcError::method_not_found());
        }
        let _request: v2::LogoutAuthRequest = parse_params(params)?;
        if self.provider.auth_methods().is_empty() {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "no auth methods were advertised; auth/logout is not applicable",
            })));
        }
        self.with_provider_timeout(self.provider.logout()).await?;
        to_value(v2::LogoutAuthResponse::new())
    }

    /// v1 `authenticate`: the v1 auth surface.  v2 connections fail closed
    /// with method-not-found; they use `auth/login` instead.
    pub(super) async fn authenticate_v1(&self, params: Value) -> Result<Value, RpcError> {
        if self.is_v2() {
            return Err(RpcError::method_not_found());
        }
        let request: AuthenticateRequest = parse_params(params)?;
        let advertised = self.provider.auth_methods();
        let method_id = v2::AuthMethodId::new(request.method_id.0.to_string());
        if !advertised.iter().any(|method| method.method_id() == &method_id) {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "auth method was not advertised at initialize",
            })));
        }
        self.with_provider_timeout(
            self.provider.login(LoginContext { method_id, metadata: request.meta.clone() }),
        )
        .await?;
        to_value(AuthenticateResponse::new())
    }

    /// v1 `logout`: only reachable when the agent advertised auth methods.
    pub(super) async fn logout_v1(&self, params: Value) -> Result<Value, RpcError> {
        if self.is_v2() {
            return Err(RpcError::method_not_found());
        }
        let _request: LogoutRequest = parse_params(params)?;
        if self.provider.auth_methods().is_empty() {
            return Err(RpcError::invalid_params().data(serde_json::json!({
                "reason": "no auth methods were advertised; logout is not applicable",
            })));
        }
        self.with_provider_timeout(self.provider.logout()).await?;
        to_value(LogoutResponse::new())
    }
}
