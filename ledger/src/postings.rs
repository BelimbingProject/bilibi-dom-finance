//! Relays a PostgreSQL commit notification from the host's listener.
//! The posting trigger publishes an identity. The ledger filters it by tenant
//! and company, and callers read the figures through an authorized facade.
use crate::PostingEvent;
use bilibi_database::Notice;

pub(crate) const CHANNEL: &str = "finance_ledger_postings";

/// `tenant_id:company_id:entry_number`, or nothing for an invalid payload.
fn parse(payload: &str) -> Option<(i64, i64, i64)> {
    let mut parts = payload.split(':').map(str::parse::<i64>);
    let keys = (
        parts.next()?.ok()?,
        parts.next()?.ok()?,
        parts.next()?.ok()?,
    );
    parts.next().is_none().then_some(keys)
}

impl crate::PostingSubscription {
    /// The next notice for the subscribed company. Reconnects and missed
    /// notices ask callers to read the current figures again.
    pub async fn next(&mut self) -> Option<PostingEvent> {
        loop {
            match self.receiver.next().await? {
                Notice::Payload(payload) => {
                    if let Some((tenant, company_id, entry_number)) = parse(&payload) {
                        if tenant == self.tenant && company_id == self.company_id {
                            return Some(PostingEvent::Posted {
                                company_id,
                                entry_number,
                            });
                        }
                    }
                }
                Notice::Refresh => return Some(PostingEvent::Refresh),
            }
        }
    }
}
