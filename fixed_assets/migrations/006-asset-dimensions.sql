-- finance/fixed_assets 006: analytical dimension tags stored on an asset.
--
-- Registration keeps the purchase line's tags when the caller omits them.
-- A partial list replaces only the dimensions it names and keeps the rest.
-- Depreciation and disposal copy the stored tags onto the lines they post.
-- The acquisition entry itself is left unchanged.
-- An asset already stored has no tags. Assets are kept, so that guard is
-- lifted only while those rows receive an empty list.

ALTER TABLE finance_fixed_assets_assets
  ADD COLUMN dimensions jsonb;

CREATE FUNCTION finance_fixed_assets_default_asset_dimensions() RETURNS trigger
LANGUAGE plpgsql AS $$
BEGIN
  IF NEW.dimensions IS NULL THEN
    NEW.dimensions := '[]'::jsonb;
  END IF;
  IF jsonb_typeof(NEW.dimensions) <> 'array' THEN
    RAISE EXCEPTION 'asset dimensions must be a list' USING ERRCODE = 'check_violation';
  END IF;
  RETURN NEW;
END;
$$;

CREATE TRIGGER finance_fixed_assets_assets_dimensions
  BEFORE INSERT ON finance_fixed_assets_assets
  FOR EACH ROW EXECUTE FUNCTION finance_fixed_assets_default_asset_dimensions();

DO $$
BEGIN
  EXECUTE 'ALTER TABLE finance_fixed_assets_assets DISABLE TRIGGER finance_fixed_assets_assets_immutable';
  UPDATE finance_fixed_assets_assets
    SET dimensions = '[]'::jsonb
    WHERE dimensions IS NULL;
  EXECUTE 'ALTER TABLE finance_fixed_assets_assets ENABLE TRIGGER finance_fixed_assets_assets_immutable';
END
$$;

ALTER TABLE finance_fixed_assets_assets
  ALTER COLUMN dimensions SET NOT NULL;

ALTER TABLE finance_fixed_assets_assets
  ADD CONSTRAINT finance_fixed_assets_assets_dimensions_array
  CHECK (jsonb_typeof(dimensions) = 'array');
