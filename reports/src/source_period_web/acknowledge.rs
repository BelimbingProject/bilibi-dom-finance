//! The accountant's check of the authority's acknowledgement: what they
//! checked, then a review, then the one write that marks the reported status
//! verified.
use super::*;

impl State {
    /// Whether this kind's rows carry a status only the source system reports.
    pub(super) fn statutory(&self) -> bool {
        self.kind == "sst" || self.kind == "payroll"
    }

    pub(super) fn check_modal(&self) -> Result<Html> {
        let mut fields = render(
            Field::in_form("check", "note")
                .id("check-note")
                .label("What you checked")
                .kind(InputKind::Textarea)
                .value(self.values.get("note").cloned().unwrap_or_default())
                .hint("Example: acknowledgement number, date and amount match the rows.")
                .errors(self.errors.get("note").cloned().unwrap_or_default())
                .attr("rows", "3")
                .required(),
        )?;
        if let Some(message) = &self.dialog_message {
            fields.push(&render(Alert {
                id: "source-period-check-alert",
                kind: StatusKind::Error,
                body: Html::text(message),
                ..Alert::default()
            })?);
        }
        let mut buttons = render(Button {
            button_type: "button",
            event: "close_check",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            id: "source-period-check-preview",
            button_type: "submit",
            event: "preview_check",
            variant: ButtonVariant::Primary,
            body: Html::text("Review check"),
            ..Button::default()
        })?);
        render(Modal {
            id: "source-period-check-modal",
            title: "Check acknowledgement",
            description: "Open the authority's acknowledgement under Source documents and compare it with the rows first.",
            cancel_event: "close_check",
            body: render(Form {
                id: "source-period-check-form",
                event: "preview_check",
                class: "mt-4",
                body: fields,
                actions: render(Actions { buttons })?,
                ..Form::default()
            })?,
            ..Modal::default()
        })
    }

    pub(super) async fn preview_check(
        &mut self,
        r: &mut LiveRequest<'_, Scope>,
        value: &Value,
    ) -> Result<()> {
        self.review = None;
        self.errors.clear();
        self.dialog_message = None;
        self.values = params::form_values_checked(value, "check", 1024).map_err(Error::refused)?;
        let company = Self::company(r.scope)?;
        let id = self.id.ok_or(Error::NotFound)?;
        let input = json!({"company_id":company,"kind":self.kind,"id":id,"note":self.values.get("note").cloned().unwrap_or_default()});
        let call = Call {
            scope: r.scope,
            credential: r.credential,
            service: PAGES,
            event: "preview_check",
            contract: ACKNOWLEDGE,
        };
        self.reviewed(r.db, &call, input, &[], "do_check").await;
        Ok(())
    }

    /// The review of a check, confirmed by "Mark verified".
    pub(super) fn check_review_modal(&self, review: &Review) -> Result<Html> {
        let facts = &review.facts;
        let mut content = render(Alert {
            kind: StatusKind::Warning,
            body: Html::text(facts["notice"].as_str().unwrap_or("")),
            ..Alert::default()
        })?;
        let fact = |title: &'static str, value: String| Fact {
            title,
            value: Html::text(&value),
            ..Fact::default()
        };
        let documents = facts["documents"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(Value::as_str)
            .collect::<Vec<_>>()
            .join(", ");
        content.push(&render(Facts {
            id: "source-period-check-facts",
            items: vec![
                fact(
                    "Schedule",
                    facts["schedule"]["source_reference"]
                        .as_str()
                        .unwrap_or("")
                        .into(),
                ),
                fact("Source documents", documents),
                fact(
                    "What you checked",
                    facts["note"].as_str().unwrap_or("").into(),
                ),
            ],
        })?);
        let mut buttons = render(Button {
            button_type: "button",
            event: "cancel_review",
            body: Html::text("Cancel"),
            ..Button::default()
        })?;
        buttons.push(&render(Button {
            button_type: "button",
            event: review.confirm,
            variant: ButtonVariant::Primary,
            body: Html::text("Mark verified"),
            ..Button::default()
        })?);
        content.push(&render(super::form::Footer {
            actions: render(Actions { buttons })?,
        })?);
        render(Modal {
            id: "source-period-check-review-modal",
            title: "Review acknowledgement check",
            description: "Record that you checked this schedule's acknowledgement.",
            cancel_event: "cancel_review",
            body: content,
            ..Modal::default()
        })
    }
}
