-- 010: Tautan customer_id secara bertahap pada transaksi & pembayaran,
-- kompatibel penuh dengan data lama (customer_id NULL tetap terbaca).
-- Jalankan setelah 009_customers_auth_profiles.sql.
BEGIN;

-- 1. Tambah kolom customer_id nullable pada tabel operasional
ALTER TABLE public.orders
  ADD COLUMN IF NOT EXISTS customer_id UUID REFERENCES public.customers(id) ON DELETE SET NULL;

ALTER TABLE public.waiting_payments
  ADD COLUMN IF NOT EXISTS customer_id UUID REFERENCES public.customers(id) ON DELETE SET NULL;

ALTER TABLE public.history_payments
  ADD COLUMN IF NOT EXISTS customer_id UUID REFERENCES public.customers(id) ON DELETE SET NULL;

ALTER TABLE public.kasbon_payments
  ADD COLUMN IF NOT EXISTS customer_id UUID REFERENCES public.customers(id) ON DELETE SET NULL;

CREATE INDEX IF NOT EXISTS idx_orders_customer_date
  ON public.orders (customer_id, order_date DESC)
  WHERE customer_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_waiting_payments_customer
  ON public.waiting_payments (customer_id)
  WHERE customer_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_history_payments_customer
  ON public.history_payments (customer_id, payment_date DESC)
  WHERE customer_id IS NOT NULL;

CREATE INDEX IF NOT EXISTS idx_kasbon_payments_customer
  ON public.kasbon_payments (customer_id, period_month DESC)
  WHERE customer_id IS NOT NULL;

-- 2. Tabel pemetaan historis tertelusuri (ditinjau admin, tidak menggabungkan nama ambigu otomatis)
CREATE TABLE IF NOT EXISTS public.customer_legacy_mappings (
  id BIGSERIAL PRIMARY KEY,
  customer_id UUID NOT NULL REFERENCES public.customers(id) ON DELETE RESTRICT,
  legacy_user_name VARCHAR(255) NOT NULL CHECK (char_length(btrim(legacy_user_name)) > 0),
  legacy_company VARCHAR(255) NOT NULL CHECK (char_length(btrim(legacy_company)) > 0),
  legacy_division VARCHAR(255) NOT NULL CHECK (char_length(btrim(legacy_division)) > 0),
  matched_orders_count INTEGER NOT NULL DEFAULT 0,
  notes TEXT NOT NULL DEFAULT '',
  mapped_by VARCHAR(255) NOT NULL,
  mapped_at TIMESTAMPTZ NOT NULL DEFAULT NOW()
);

CREATE INDEX IF NOT EXISTS idx_customer_legacy_mappings_customer
  ON public.customer_legacy_mappings (customer_id, mapped_at DESC);

ALTER TABLE public.customer_legacy_mappings ENABLE ROW LEVEL SECURITY;
REVOKE ALL ON public.customer_legacy_mappings FROM PUBLIC, anon, authenticated;
REVOKE ALL ON SEQUENCE public.customer_legacy_mappings_id_seq FROM PUBLIC, anon, authenticated;
GRANT ALL ON public.customer_legacy_mappings TO service_role;
GRANT USAGE, SELECT ON SEQUENCE public.customer_legacy_mappings_id_seq TO service_role;

-- 3. Perbarui trigger & RPC waiting payment agar meneruskan customer_id secara atomik
-- sambil tetap menerima data lama dengan customer_id NULL.
CREATE OR REPLACE FUNCTION public.enforce_cash_waiting_transition()
RETURNS TRIGGER LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
BEGIN
  IF NEW.payment_method IS DISTINCT FROM 'Kasbon' AND NOT EXISTS (
    SELECT 1 FROM public.waiting_payments w JOIN public.order_payment_status s USING(order_number)
    WHERE w.order_number=NEW.order_number AND s.status='waiting'
      AND w.user_name=NEW.user_name AND w.company=NEW.company AND w.division=NEW.division
      AND w.location=NEW.location AND w.items=NEW.items AND w.total_price=NEW.total_price
      AND w.order_day=NEW.order_day AND w.order_date=NEW.order_date
      AND w.payment_method=NEW.payment_method AND w.notes=COALESCE(NEW.notes,'')
      AND w.customer_id IS NOT DISTINCT FROM NEW.customer_id
      AND w.created_at=NEW.created_at
  ) THEN RAISE EXCEPTION 'CASH_REQUIRES_WAITING_CONFIRMATION'; END IF;
  RETURN NEW;
END;
$$;

CREATE OR REPLACE FUNCTION public.create_waiting_order(p_order JSONB, p_token_hash TEXT)
RETURNS JSONB LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
DECLARE
  v_wait public.waiting_payments%ROWTYPE;
  v_existing public.order_payment_status%ROWTYPE;
  v_previous JSONB;
  v_customer_id UUID;
BEGIN
  v_customer_id := NULLIF(btrim(COALESCE(p_order->>'customer_id', '')), '')::uuid;
  PERFORM pg_catalog.pg_advisory_xact_lock(public.waiting_identity_lock_key(
    p_order->>'user_name',p_order->>'company',p_order->>'division'));
  SELECT * INTO v_existing FROM public.order_payment_status WHERE status_token_hash=p_token_hash;
  IF FOUND THEN
    IF v_existing.status='waiting' THEN
      SELECT to_jsonb(w) INTO v_previous FROM public.waiting_payments w WHERE order_number=v_existing.order_number;
    ELSIF v_existing.status='paid' THEN
      SELECT to_jsonb(o) INTO v_previous FROM public.orders o WHERE order_number=v_existing.order_number;
    ELSE RAISE EXCEPTION 'WAITING_ALREADY_PROCESSED';
    END IF;
    IF v_previous IS NULL OR
      public.normalize_waiting_identity(v_previous->>'user_name') <> public.normalize_waiting_identity(p_order->>'user_name') OR
      public.normalize_waiting_identity(v_previous->>'company') <> public.normalize_waiting_identity(p_order->>'company') OR
      public.normalize_waiting_identity(v_previous->>'division') <> public.normalize_waiting_identity(p_order->>'division') THEN
      RAISE EXCEPTION 'WAITING_ALREADY_PROCESSED';
    END IF;
    RETURN v_previous || jsonb_build_object('payment_status',v_existing.status);
  END IF;
  INSERT INTO public.waiting_payments
    (order_number,customer_id,user_name,company,division,location,items,total_price,order_day,order_date,payment_method,notes,created_at)
  VALUES (p_order->>'order_number',v_customer_id,p_order->>'user_name',p_order->>'company',p_order->>'division',
    p_order->>'location',p_order->'items',(p_order->>'total_price')::integer,p_order->>'order_day',
    (p_order->>'order_date')::date,'Cash',COALESCE(p_order->>'notes',''),clock_timestamp())
  RETURNING * INTO v_wait;
  INSERT INTO public.order_payment_status(order_number,status_token_hash)
    VALUES(v_wait.order_number,p_token_hash);
  RETURN to_jsonb(v_wait);
END;
$$;

CREATE OR REPLACE FUNCTION public.settle_waiting_order(p_order_number TEXT, p_action TEXT, p_admin TEXT)
RETURNS JSONB LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
DECLARE
  v_wait public.waiting_payments%ROWTYPE;
  v_status public.order_payment_status%ROWTYPE;
  v_order public.orders%ROWTYPE;
BEGIN
  IF p_action NOT IN ('pay','delete') THEN RAISE EXCEPTION 'WAITING_INVALID_ACTION'; END IF;
  SELECT * INTO v_wait FROM public.waiting_payments WHERE order_number=p_order_number;
  IF FOUND THEN
    PERFORM pg_catalog.pg_advisory_xact_lock(public.waiting_identity_lock_key(v_wait.user_name,v_wait.company,v_wait.division));
  END IF;
  SELECT * INTO v_status FROM public.order_payment_status WHERE order_number=p_order_number FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'WAITING_NOT_FOUND'; END IF;
  IF v_status.status <> 'waiting' THEN
    IF (v_status.status='paid' AND p_action='pay') OR (v_status.status='deleted' AND p_action='delete') THEN
      RETURN jsonb_build_object('status',v_status.status,'order_number',p_order_number);
    END IF;
    RAISE EXCEPTION 'WAITING_ALREADY_PROCESSED';
  END IF;
  SELECT * INTO v_wait FROM public.waiting_payments WHERE order_number=p_order_number FOR UPDATE;
  IF NOT FOUND THEN RAISE EXCEPTION 'WAITING_NOT_FOUND'; END IF;
  IF p_action='pay' THEN
    INSERT INTO public.orders
      (order_number,customer_id,user_name,company,division,location,items,total_price,order_day,order_date,payment_method,notes,created_at)
    VALUES(v_wait.order_number,v_wait.customer_id,v_wait.user_name,v_wait.company,v_wait.division,v_wait.location,v_wait.items,
      v_wait.total_price,v_wait.order_day,v_wait.order_date,v_wait.payment_method,v_wait.notes,v_wait.created_at)
    RETURNING * INTO v_order;
  END IF;
  UPDATE public.order_payment_status
    SET status=CASE WHEN p_action='pay' THEN 'paid' ELSE 'deleted' END,
      order_id=CASE WHEN p_action='pay' THEN v_order.id ELSE NULL END,
      processed_by=p_admin,updated_at=clock_timestamp()
    WHERE order_number=p_order_number;
  DELETE FROM public.waiting_payments WHERE order_number=p_order_number;
  RETURN jsonb_build_object('status',CASE WHEN p_action='pay' THEN 'paid' ELSE 'deleted' END,
    'order_number',p_order_number,'customer_id',v_wait.customer_id);
END;
$$;

-- Pencocokan pembayaran atomik: hanya melunasi jika tepat 1 waiting_payment yang cocok tanpa ambigu.
CREATE OR REPLACE FUNCTION public.record_payment_and_settle_waiting(
  p_record JSONB, p_message_id TEXT, p_received_at TIMESTAMPTZ, p_actor TEXT)
RETURNS JSONB LANGUAGE plpgsql SECURITY DEFINER SET search_path = '' AS $$
DECLARE
  v_payment public.history_payments%ROWTYPE;
  v_number TEXT;
  v_customer_id UUID;
  v_match_count INTEGER := 0;
  v_settled JSONB := '[]'::jsonb;
  v_ambiguous BOOLEAN := FALSE;
BEGIN
  PERFORM pg_catalog.pg_advisory_xact_lock(public.waiting_identity_lock_key(
    p_record->>'user_name',p_record->>'company',p_record->>'division'));
  INSERT INTO public.history_payments
    (user_name,company,division,payment_date,whatsapp_message_id,updated_by)
  VALUES(p_record->>'user_name',p_record->>'company',p_record->>'division',
    (p_record->>'payment_date')::date,p_message_id,p_record->>'updated_by')
  ON CONFLICT (whatsapp_message_id) DO NOTHING
  RETURNING * INTO v_payment;
  IF NOT FOUND THEN RETURN NULL; END IF;

  SELECT count(*), min(order_number)
    INTO v_match_count, v_number
    FROM public.waiting_payments
    WHERE public.normalize_waiting_identity(user_name)=public.normalize_waiting_identity(p_record->>'user_name')
      AND public.normalize_waiting_identity(company)=public.normalize_waiting_identity(p_record->>'company')
      AND public.normalize_waiting_identity(division)=public.normalize_waiting_identity(p_record->>'division')
      AND created_at <= p_received_at;

  IF v_match_count = 1 AND v_number IS NOT NULL THEN
    SELECT customer_id INTO v_customer_id FROM public.waiting_payments WHERE order_number=v_number;
    PERFORM public.settle_waiting_order(v_number,'pay',p_actor);
    UPDATE public.order_payment_status SET history_payment_id=v_payment.id WHERE order_number=v_number;
    IF v_customer_id IS NOT NULL THEN
      UPDATE public.history_payments SET customer_id=v_customer_id WHERE id=v_payment.id;
      v_payment.customer_id := v_customer_id;
    END IF;
    v_settled := jsonb_build_array(v_number);
  ELSIF v_match_count > 1 THEN
    v_ambiguous := TRUE;
  END IF;

  RETURN to_jsonb(v_payment) || jsonb_build_object(
    'settled_orders', v_settled,
    'ambiguous_match', v_ambiguous,
    'needs_admin_review', v_ambiguous
  );
END;
$$;

NOTIFY pgrst, 'reload schema';
COMMIT;
