//! The customer filter beside the invoices toolbar. The shared toolbar has
//! no combobox, so this one posts the same `filter` event and names the
//! customer first, with the code muted.
use super::render;
use crate::records::Customer;
use bilibi_database::Result;
use bilibi_ui::{Choice, Combobox, Form, Html};

#[derive(askama::Template)]
#[template(
    source = r#"<div id="receivables-invoices-filter-region" class="flex flex-wrap items-start gap-x-3">{{ toolbar }}{{ customer }}</div>"#,
    ext = "html"
)]
pub(super) struct InvoiceFilters {
    pub toolbar: Html,
    pub customer: Html,
}

pub(super) fn customer_filter(selected: &str, customers: &[Customer]) -> Result<Html> {
    let mut choices = vec![Choice::new("All customers", "")];
    choices.extend(customers.iter().map(|customer| {
        Choice::new(&customer.name, customer.id.to_string()).detail(&customer.code)
    }));
    render(Form {
        id: "receivables-invoices-customer-filter",
        event: "filter",
        change: true,
        class: "ui-compact-controls mb-2 w-full sm:w-fit sm:min-w-36",
        body: render(
            Combobox::new("receivables-invoices-customer", "filters[customer]")
                .aria_label("Filter by customer")
                .placeholder("All customers")
                .wrapper_class("mb-0")
                .value(selected)
                .options(choices),
        )?,
        actions: Html::EMPTY,
    })
}
