//! The CLI's control requests: permission decisions for its tools.

use std::sync::Arc;

use super::{Actor, Internal};
use crate::Decision;
use crate::claude::args::ask_user_tool;
use crate::claude::protocol::{CanUseTool, Envelope, error_response, permission_response};

impl Actor {
    pub(super) fn on_control_request(&mut self, generation: u64, env: &Envelope) {
        let req: CanUseTool = serde_json::from_value(env.request.clone()).unwrap_or_default();
        if req.subtype != "can_use_tool" {
            let reply = error_response(
                &env.request_id,
                &format!("OpenChef does not support {}", req.subtype),
            );
            return self.write(generation, &reply);
        }
        let ask_user = self.spec.ask_user.as_ref().map(ask_user_tool);
        if self.active(generation).is_none() {
            return self.write(
                generation,
                &permission_response(
                    &env.request_id,
                    &req.input,
                    &Decision::deny("no OpenChef turn is active"),
                ),
            );
        }
        if ask_user.as_deref() == Some(req.tool_name.as_str()) {
            return self.write(
                generation,
                &permission_response(&env.request_id, &req.input, &Decision::allow()),
            );
        }
        // Register the cancel token now, in stream order: a control_cancel_request read
        // right after must find it.
        let token = self.life.child_token();
        if let Some(g) = self.generations.get_mut(&generation) {
            drop(g.perms.insert(env.request_id.clone(), token.clone()));
        }
        let request = req.approval_request(self.session.clone(), &env.request);
        let approver = Arc::clone(&self.spec.approver);
        let tx = self.internal_tx.clone();
        let request_id = env.request_id.clone();
        drop(tokio::spawn(async move {
            let decision = approver.approve(request, token).await.unwrap_or_else(|e| {
                Decision::deny(format!("OpenChef could not decide this request: {e}"))
            });
            drop(tx.send(Internal::Decided {
                generation,
                request_id,
                input: req.input,
                decision,
            }));
        }));
    }
}
