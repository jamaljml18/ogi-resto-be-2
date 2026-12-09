-- Apply after 012. No automatic historical identity matching or deletion.
BEGIN;

CREATE OR REPLACE FUNCTION public.update_customer_profile_with_history(
  p_customer_id UUID, p_profile JSONB, p_change_type TEXT, p_actor TEXT)
RETURNS JSONB LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
DECLARE v_before public.customers%ROWTYPE; v_after public.customers%ROWTYPE;
BEGIN
  SELECT * INTO STRICT v_before FROM public.customers WHERE id=p_customer_id FOR UPDATE;
  UPDATE public.customers SET full_name=p_profile->>'full_name',
    company=p_profile->>'company', division=p_profile->>'division',
    default_location=p_profile->>'default_location', profile_completed=TRUE,
    username=CASE WHEN p_profile ? 'username' THEN p_profile->>'username' ELSE username END
  WHERE id=p_customer_id RETURNING * INTO v_after;
  INSERT INTO public.customer_profile_history(customer_id,change_type,before_full_name,after_full_name,
    before_company,after_company,before_division,after_division,changed_by)
  VALUES(p_customer_id,CASE WHEN NOT v_before.profile_completed THEN 'initial' ELSE p_change_type END,
    v_before.full_name,v_after.full_name,v_before.company,v_after.company,
    v_before.division,v_after.division,p_actor);
  RETURN to_jsonb(v_after);
END; $$;

-- Explicit admin-reviewed mapping, all updates and audit commit together.
CREATE OR REPLACE FUNCTION public.map_legacy_customer(
  p_customer_id UUID,p_name TEXT,p_company TEXT,p_division TEXT,p_notes TEXT,p_actor TEXT)
RETURNS JSONB LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
DECLARE v_table TEXT; v_conflict BOOLEAN; v_count INTEGER; v_audit public.customer_legacy_mappings%ROWTYPE;
BEGIN
  PERFORM 1 FROM public.customers WHERE id=p_customer_id FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'CUSTOMER_NOT_FOUND'; END IF;
  PERFORM pg_catalog.pg_advisory_xact_lock(public.waiting_identity_lock_key(p_name,p_company,p_division));
  FOREACH v_table IN ARRAY ARRAY['orders','waiting_payments','history_payments','kasbon_payments'] LOOP
    EXECUTE format('SELECT EXISTS(SELECT 1 FROM public.%I WHERE lower(btrim(user_name))=lower(btrim($1))
      AND lower(btrim(company))=lower(btrim($2)) AND lower(btrim(division))=lower(btrim($3))
      AND customer_id IS NOT NULL AND customer_id<>$4)',v_table)
      INTO v_conflict USING p_name,p_company,p_division,p_customer_id;
    IF v_conflict THEN RAISE EXCEPTION 'LEGACY_IDENTITY_ALREADY_OWNED'; END IF;
  END LOOP;
  FOREACH v_table IN ARRAY ARRAY['orders','waiting_payments','history_payments','kasbon_payments'] LOOP
    EXECUTE format('UPDATE public.%I SET customer_id=$4 WHERE customer_id IS NULL
      AND lower(btrim(user_name))=lower(btrim($1)) AND lower(btrim(company))=lower(btrim($2))
      AND lower(btrim(division))=lower(btrim($3))',v_table)
      USING p_name,p_company,p_division,p_customer_id;
    IF v_table='orders' THEN GET DIAGNOSTICS v_count = ROW_COUNT; END IF;
  END LOOP;
  INSERT INTO public.customer_legacy_mappings(customer_id,legacy_user_name,legacy_company,legacy_division,
    matched_orders_count,notes,mapped_by)
    VALUES(p_customer_id,p_name,p_company,p_division,v_count,p_notes,p_actor) RETURNING * INTO v_audit;
  RETURN to_jsonb(v_audit);
END; $$;

-- Old purchase events remain available for audit but are excluded from verified metrics.
ALTER TABLE public.ml_recommendation_events ADD COLUMN IF NOT EXISTS purchase_verified BOOLEAN NOT NULL DEFAULT FALSE;
CREATE TABLE IF NOT EXISTS public.ml_order_attributions (
  order_number VARCHAR(50) NOT NULL,
  menu_id VARCHAR(50) NOT NULL,
  customer_id UUID REFERENCES public.customers(id) ON DELETE SET NULL,
  request_id VARCHAR(80) NOT NULL,
  model_version VARCHAR(80) NOT NULL,
  source VARCHAR(40) NOT NULL,
  created_at TIMESTAMPTZ NOT NULL DEFAULT NOW(),
  PRIMARY KEY(order_number,menu_id)
);
ALTER TABLE public.ml_order_attributions ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON public.ml_order_attributions FROM PUBLIC,anon,authenticated;
GRANT ALL ON public.ml_order_attributions TO service_role;

CREATE OR REPLACE FUNCTION public.emit_order_purchase_events(p_order_number TEXT)
RETURNS VOID LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
BEGIN
  PERFORM pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended('ogi-attribution:'||p_order_number,0));
  INSERT INTO public.ml_recommendation_events(event_id,customer_id,menu_id,event_type,request_id,
    model_version,source,order_number,order_date,purchase_verified)
  SELECT 'pur:'||o.order_number||':'||a.menu_id,o.customer_id,a.menu_id,'purchase',a.request_id,
    a.model_version,a.source,o.order_number,o.order_date,TRUE
  FROM public.orders o JOIN public.ml_order_attributions a ON a.order_number=o.order_number
  WHERE o.order_number=p_order_number AND o.customer_id IS NOT DISTINCT FROM a.customer_id
    AND EXISTS(SELECT 1 FROM jsonb_array_elements(o.items) item WHERE item->>'id'=a.menu_id)
  ON CONFLICT(event_id) DO UPDATE SET purchase_verified=TRUE,
    customer_id=EXCLUDED.customer_id,request_id=EXCLUDED.request_id,
    model_version=EXCLUDED.model_version,source=EXCLUDED.source,order_date=EXCLUDED.order_date;
END; $$;

CREATE OR REPLACE FUNCTION public.register_order_attribution(p_order_number TEXT,p_attributions JSONB)
RETURNS VOID LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
DECLARE v_order JSONB; v_attr JSONB; v_impression public.ml_recommendation_events%ROWTYPE;
BEGIN
  PERFORM pg_catalog.pg_advisory_xact_lock(pg_catalog.hashtextextended('ogi-attribution:'||p_order_number,0));
  SELECT to_jsonb(o) INTO v_order FROM public.orders o WHERE order_number=p_order_number;
  IF v_order IS NULL THEN
    SELECT to_jsonb(w) INTO v_order FROM public.waiting_payments w WHERE order_number=p_order_number;
  END IF;
  IF v_order IS NULL THEN RETURN; END IF;
  FOR v_attr IN SELECT value FROM jsonb_array_elements(p_attributions) LIMIT 20 LOOP
    IF NOT EXISTS(SELECT 1 FROM jsonb_array_elements(v_order->'items') it WHERE it->>'id'=v_attr->>'menu_id') THEN CONTINUE; END IF;
    SELECT * INTO v_impression FROM public.ml_recommendation_events
    WHERE event_type='impression' AND request_id=v_attr->>'request_id' AND menu_id=v_attr->>'menu_id'
      AND customer_id IS NOT DISTINCT FROM NULLIF(v_order->>'customer_id','')::uuid
    ORDER BY created_at ASC LIMIT 1;
    IF NOT FOUND THEN CONTINUE; END IF;
    INSERT INTO public.ml_order_attributions(order_number,menu_id,customer_id,request_id,model_version,source)
    VALUES(p_order_number,v_impression.menu_id,v_impression.customer_id,v_impression.request_id,
      v_impression.model_version,v_impression.source) ON CONFLICT DO NOTHING;
  END LOOP;
  PERFORM public.emit_order_purchase_events(p_order_number);
END; $$;

CREATE OR REPLACE FUNCTION public.on_order_record_purchase()
RETURNS TRIGGER LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
BEGIN
  BEGIN
    PERFORM public.emit_order_purchase_events(NEW.order_number);
  EXCEPTION WHEN OTHERS THEN
    -- Settlement must succeed even during an analytics outage. Reconcile retained attribution later.
    RAISE WARNING 'Analytics pending for order %: %', NEW.order_number, SQLSTATE;
  END;
  RETURN NEW;
END; $$;
DROP TRIGGER IF EXISTS order_record_purchase ON public.orders;
CREATE TRIGGER order_record_purchase AFTER INSERT ON public.orders
  FOR EACH ROW EXECUTE FUNCTION public.on_order_record_purchase();

REVOKE ALL ON FUNCTION public.update_customer_profile_with_history(UUID,JSONB,TEXT,TEXT),
  public.map_legacy_customer(UUID,TEXT,TEXT,TEXT,TEXT,TEXT),
  public.emit_order_purchase_events(TEXT),public.register_order_attribution(TEXT,JSONB),
  public.on_order_record_purchase() FROM PUBLIC,anon,authenticated;
GRANT EXECUTE ON FUNCTION public.update_customer_profile_with_history(UUID,JSONB,TEXT,TEXT),
  public.map_legacy_customer(UUID,TEXT,TEXT,TEXT,TEXT,TEXT),
  public.emit_order_purchase_events(TEXT),public.register_order_attribution(TEXT,JSONB),
  public.on_order_record_purchase() TO service_role;
NOTIFY pgrst,'reload schema';
COMMIT;
