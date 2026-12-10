-- 015: RPC atomik hapus pesanan admin + sinkronisasi otomatis Kasbon Bulanan.
-- Jalankan setelah migrasi 001-014.
-- Ketika admin menghapus pesanan:
-- 1. Mengunci periode karyawan dengan advisory lock agar tidak bentrok dengan pelunasan/edit kasbon.
-- 2. Menghapus audit edit item (order_item_changes) yang ber-FK ON DELETE RESTRICT serta
--    atribusi & event pembelian ML terkait nomor pesanan tersebut.
-- 3. Menghapus baris pesanan pada public.orders.
-- 4. Jika pesanan memakai metode Kasbon, menghitung sisa kasbon karyawan di bulan tersebut:
--    - Jika sisa <= 0: menghapus catatan public.kasbon_payments periode tersebut.
--    - Jika masih ada sisa > 0: memperbarui kasbon_amount pada public.kasbon_payments.

BEGIN;

CREATE OR REPLACE FUNCTION public.delete_order_and_sync_kasbon(
  p_order_number TEXT,
  p_actor TEXT
)
RETURNS JSONB
LANGUAGE plpgsql
SECURITY DEFINER
SET search_path = ''
AS $$
DECLARE
  v_order public.orders%ROWTYPE;
  v_period DATE;
  v_remaining_kasbon BIGINT := 0;
  v_kasbon_deleted BOOLEAN := FALSE;
BEGIN
  IF p_order_number IS NULL OR char_length(btrim(p_order_number)) = 0 THEN
    RAISE EXCEPTION 'ORDER_NOT_FOUND';
  END IF;

  SELECT * INTO v_order
  FROM public.orders
  WHERE order_number = p_order_number;

  IF NOT FOUND THEN
    RAISE EXCEPTION 'ORDER_NOT_FOUND';
  END IF;

  v_period := date_trunc('month', v_order.order_date)::date;

  -- Serialisasi terhadap pelunasan & edit kasbon pada periode karyawan yang sama
  PERFORM pg_catalog.pg_advisory_xact_lock(
    public.order_employee_period_lock(
      v_order.user_name,
      v_order.company,
      v_order.division,
      v_period
    )
  );

  -- Kunci baris pesanan
  SELECT * INTO v_order
  FROM public.orders
  WHERE order_number = p_order_number
  FOR UPDATE;

  IF NOT FOUND THEN
    RAISE EXCEPTION 'ORDER_NOT_FOUND';
  END IF;

  -- 1. Bersihkan tabel anak yang mereferensi order (ON DELETE RESTRICT) & atribusi ML
  DELETE FROM public.order_item_changes
  WHERE order_id = v_order.id;

  IF to_regclass('public.ml_order_attributions') IS NOT NULL THEN
    DELETE FROM public.ml_order_attributions
    WHERE order_number = v_order.order_number;
  END IF;

  IF to_regclass('public.ml_recommendation_events') IS NOT NULL THEN
    DELETE FROM public.ml_recommendation_events
    WHERE event_type = 'purchase'
      AND order_number = v_order.order_number;
  END IF;

  -- 2. Hapus pesanan utama
  DELETE FROM public.orders
  WHERE id = v_order.id;

  -- 3. Sinkronkan Kasbon Bulanan apabila pesanan menggunakan metode Kasbon
  IF v_order.payment_method = 'Kasbon' THEN
    SELECT COALESCE(SUM(o.total_price), 0)
    INTO v_remaining_kasbon
    FROM public.orders o
    WHERE lower(btrim(o.user_name)) = lower(btrim(v_order.user_name))
      AND lower(btrim(o.company)) = lower(btrim(v_order.company))
      AND lower(btrim(o.division)) = lower(btrim(v_order.division))
      AND o.payment_method = 'Kasbon'
      AND o.order_date >= v_period
      AND o.order_date < (v_period + interval '1 month');

    IF v_remaining_kasbon <= 0 THEN
      DELETE FROM public.kasbon_payments k
      WHERE k.period_month = v_period
        AND lower(btrim(k.user_name)) = lower(btrim(v_order.user_name))
        AND lower(btrim(k.company)) = lower(btrim(v_order.company))
        AND lower(btrim(k.division)) = lower(btrim(v_order.division));
      v_kasbon_deleted := TRUE;
    ELSE
      UPDATE public.kasbon_payments k
      SET kasbon_amount = v_remaining_kasbon,
          updated_at = clock_timestamp(),
          updated_by = COALESCE(NULLIF(btrim(p_actor), ''), 'admin')
      WHERE k.period_month = v_period
        AND lower(btrim(k.user_name)) = lower(btrim(v_order.user_name))
        AND lower(btrim(k.company)) = lower(btrim(v_order.company))
        AND lower(btrim(k.division)) = lower(btrim(v_order.division));
    END IF;
  END IF;

  RETURN jsonb_build_object(
    'deleted', TRUE,
    'order', to_jsonb(v_order),
    'is_kasbon', (v_order.payment_method = 'Kasbon'),
    'remaining_kasbon', v_remaining_kasbon,
    'kasbon_record_deleted', v_kasbon_deleted
  );
END;
$$;

REVOKE ALL ON FUNCTION public.delete_order_and_sync_kasbon(TEXT, TEXT)
  FROM PUBLIC, anon, authenticated;
GRANT EXECUTE ON FUNCTION public.delete_order_and_sync_kasbon(TEXT, TEXT)
  TO service_role;

NOTIFY pgrst, 'reload schema';
COMMIT;
