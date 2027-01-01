ALTER TABLE finance_receivables_mail ADD COLUMN failure_reason text;

UPDATE finance_receivables_mail
SET failure_reason = 'Delivery could not be confirmed. Check with the recipient before sending again.'
WHERE status = 'sending' AND failure_reason IS NULL;
