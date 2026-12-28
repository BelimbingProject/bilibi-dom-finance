//! The Companies right that records a new customer or supplier, for the Finance
//! writes and pages that add one. Core Company owns the rule and proves it
//! again when the relationship is written (`bilibi_company::assign_relationship`);
//! here a review and a page ask first, so a person learns which role to ask for
//! before they fill anything in.
use bilibi_database::Result;
use bilibi_tenancy::{ProofClient, Scope};

/// What one relationship role needs, and the words for asking for it.
#[derive(Clone, Copy, Debug)]
pub struct PartnerRight {
    capability: &'static str,
    /// "customer" or "supplier".
    noun: &'static str,
    /// The permission as the Roles page names it.
    permission: &'static str,
    /// The built-in Platform role that holds it.
    role: &'static str,
}
impl PartnerRight {
    pub const CUSTOMER: Self = Self {
        capability: bilibi_company::CUSTOMERS,
        noun: "customer",
        permission: "Edit customers",
        role: "Sales",
    };
    pub const SUPPLIER: Self = Self {
        capability: bilibi_company::VENDORS,
        noun: "supplier",
        permission: "Edit vendors",
        role: "Supply chain",
    };
    /// The right for a Core relationship role code; `None` when the role
    /// needs none.
    pub fn for_role(code: &str) -> Option<Self> {
        match code {
            "customer" => Some(Self::CUSTOMER),
            "vendor" => Some(Self::SUPPLIER),
            _ => None,
        }
    }
    /// Whether `scope` may record a new one, without logging a decision.
    pub async fn held(self, client: &dyn ProofClient, scope: &Scope) -> Result<bool> {
        if scope.principal().is_some() {
            return Ok(true);
        }
        Ok(
            bilibi_authz::holds_proof(client, scope, bilibi_company::UPDATE).await?
                && (bilibi_authz::holds_proof(client, scope, self.capability).await?
                    || bilibi_authz::holds_proof(client, scope, bilibi_company::TENANT_WIDE)
                        .await?),
        )
    }
    /// The refusal of a write that needs the right.
    pub fn refusal(self) -> String {
        format!(
            "{} The built-in {} role includes it.",
            bilibi_ui::forbidden_without_permission(
                &format!("add a new {}", self.noun),
                self.permission
            ),
            self.role
        )
    }
    /// What an Add dialog says to a person without the right, who can still
    /// add a company or person that Companies already records.
    pub fn existing_only(self) -> String {
        format!(
            "You can add {}s already recorded in Companies. {}",
            self.noun,
            self.create_hint()
        )
    }
    /// The hint on a field that offers no "Create" without the right.
    pub fn create_hint(self) -> String {
        format!(
            "To add a new {}, ask an administrator for the {} role.",
            self.noun, self.role
        )
    }
}
