BEGIN;
INSERT INTO public.customers(id,auth_user_id,email,full_name,division,profile_completed)
VALUES('00000000-0000-0000-0000-000000000001','10000000-0000-0000-0000-000000000001','a@example.invalid','Buyer','IT',true);
INSERT INTO public.menus(id,name,price,category) VALUES('test-food','Test food',10000,'Lauk');
SELECT public.update_customer_profile_with_history('00000000-0000-0000-0000-000000000001',
  '{"full_name":"Buyer Corrected","company":"PT BMT","division":"IT","default_location":"Lobby","username":"buyer"}','correction','test');
DO $$ BEGIN
 IF (SELECT count(*) FROM public.customer_profile_history) <> 1 THEN RAISE EXCEPTION 'Missing audit'; END IF;
 IF has_function_privilege('authenticated','public.register_order_attribution(text,jsonb)','EXECUTE') THEN RAISE EXCEPTION 'Public purchase permission'; END IF;
END $$;
SELECT public.create_waiting_order('{
 "order_number":"ORD-TEST-DB","customer_id":"00000000-0000-0000-0000-000000000001",
 "user_name":"Buyer Corrected","company":"PT BMT","division":"IT","location":"Lobby",
 "items":[{"id":"test-food","qty":1,"price":10000,"subtotal":10000}],"total_price":10000,
 "order_day":"Kamis","order_date":"2026-12-10","notes":""}',repeat('a',64));
INSERT INTO public.ml_recommendation_events(event_id,customer_id,menu_id,event_type,request_id,model_version,source)
 VALUES('imp:test','00000000-0000-0000-0000-000000000001','test-food','impression','req-test','test','item_cf');
SELECT public.register_order_attribution('ORD-TEST-DB','[{"menu_id":"test-food","request_id":"req-test"},{"menu_id":"unbought","request_id":"req-test"}]');
DO $$ BEGIN
 IF EXISTS(SELECT 1 FROM public.ml_recommendation_events WHERE event_type='purchase') THEN RAISE EXCEPTION 'Pending counted'; END IF;
 IF (SELECT count(*) FROM public.ml_order_attributions)<>1 THEN RAISE EXCEPTION 'Invalid attribution accepted'; END IF;
END $$;
-- Admin settlement shares the INSERT trigger with the bot RPC.
SELECT public.settle_waiting_order('ORD-TEST-DB','pay','test-admin');
SELECT public.settle_waiting_order('ORD-TEST-DB','pay','test-admin');
SELECT public.emit_order_purchase_events('ORD-TEST-DB');
DO $$ BEGIN
 IF (SELECT count(*) FROM public.ml_recommendation_events WHERE event_type='purchase' AND purchase_verified)<>1 THEN RAISE EXCEPTION 'Missing or duplicate purchase'; END IF;
END $$;
-- Exercise the exact Baileys RPC, not just the admin endpoint.
SELECT public.create_waiting_order('{
 "order_number":"ORD-TEST-BOT","customer_id":"00000000-0000-0000-0000-000000000001",
 "user_name":"Buyer Corrected","company":"PT BMT","division":"IT","location":"Lobby",
 "items":[{"id":"test-food","qty":1}],"total_price":10000,
 "order_day":"Kamis","order_date":"2026-12-10","notes":""}',repeat('b',64));
SELECT public.register_order_attribution('ORD-TEST-BOT','[{"menu_id":"test-food","request_id":"req-test"}]');
SELECT public.record_payment_and_settle_waiting('{"user_name":"buyer corrected","company":"pt bmt","division":"it","payment_date":"2026-12-10","updated_by":"test"}',
 'test-bot-id',clock_timestamp(),'baileys');
SELECT public.record_payment_and_settle_waiting('{"user_name":"buyer corrected","company":"pt bmt","division":"it","payment_date":"2026-12-10","updated_by":"test"}',
 'test-bot-id',clock_timestamp(),'baileys');
DO $$ BEGIN
 IF (SELECT count(*) FROM public.ml_recommendation_events WHERE event_type='purchase' AND purchase_verified)<>2 THEN RAISE EXCEPTION 'Bot purchase missing or duplicated'; END IF;
END $$;
-- Legacy data is connected only by an explicit reviewed mapping.
INSERT INTO public.orders(order_number,user_name,company,division,location,items,total_price,order_day,order_date,payment_method)
VALUES('ORD-LEGACY-TEST','Old Name','PT BMT','IT','Lobby','[]',10000,'Kamis','2026-12-10','Kasbon');
SELECT public.map_legacy_customer('00000000-0000-0000-0000-000000000001','Old Name','PT BMT','IT','reviewed','admin');
DO $$ BEGIN
 IF NOT EXISTS(SELECT 1 FROM public.orders WHERE order_number='ORD-LEGACY-TEST' AND customer_id='00000000-0000-0000-0000-000000000001') THEN RAISE EXCEPTION 'Mapping failed'; END IF;
END $$;
-- Late registration still records a genuine Kasbon immediately.
INSERT INTO public.orders(order_number,customer_id,user_name,company,division,location,items,total_price,order_day,order_date,payment_method)
VALUES('ORD-KASBON-TEST','00000000-0000-0000-0000-000000000001','Buyer Corrected','PT BMT','IT','Lobby','[{"id":"test-food","qty":1}]',10000,'Kamis','2026-12-10','Kasbon');
SELECT public.register_order_attribution('ORD-KASBON-TEST','[{"menu_id":"test-food","request_id":"req-test"}]');
SELECT public.register_order_attribution('ORD-KASBON-TEST','[{"menu_id":"test-food","request_id":"req-test"}]');
SELECT public.create_waiting_order('{
 "order_number":"ORD-CANCEL-TEST","customer_id":"00000000-0000-0000-0000-000000000001",
 "user_name":"Buyer Corrected","company":"PT BMT","division":"IT","location":"Lobby",
 "items":[{"id":"test-food","qty":1}],"total_price":10000,
 "order_day":"Kamis","order_date":"2026-12-10","notes":""}',repeat('c',64));
SELECT public.register_order_attribution('ORD-CANCEL-TEST','[{"menu_id":"test-food","request_id":"req-test"}]');
SELECT public.settle_waiting_order('ORD-CANCEL-TEST','delete','admin');
SELECT public.emit_order_purchase_events('ORD-CANCEL-TEST');
DO $$ BEGIN
 IF (SELECT count(*) FROM public.ml_recommendation_events WHERE event_type='purchase' AND purchase_verified)<>3 THEN RAISE EXCEPTION 'Kasbon/cancel count wrong'; END IF;
 IF EXISTS(SELECT 1 FROM public.ml_recommendation_events WHERE order_number='ORD-CANCEL-TEST' AND event_type='purchase') THEN RAISE EXCEPTION 'Cancelled purchase counted'; END IF;
END $$;
ROLLBACK;
