WITH events AS (
  SELECT b.source_id,b.message->>'booking_date' AS booked_on,b.outcome o,m.seq
  FROM booking_results b JOIN ledger_membership m USING(platform,event_key)
  WHERE m.book=:'book' AND b.platform=:'platform' AND (:'run'='' OR b.message->>'native_trial'=:'run') AND (:'through'='' OR m.seq<=nullif(:'through','')::bigint)
), lots AS (
  SELECT e.source_id,ord-1 line,CASE WHEN completion.pricing IS NULL THEN x
    ELSE jsonb_set(x,'{pricing}',completion.pricing) END x,e.seq,e.booked_on FROM events e
  CROSS JOIN LATERAL jsonb_array_elements(coalesce(e.o->'bookings',jsonb_build_array(e.o))) WITH ORDINALITY a(x,ord)
  LEFT JOIN LATERAL (SELECT f.o->'pricing' pricing FROM events f WHERE
    f.o->>'status' IN ('purchase_fixed','gold_fixed') AND f.o->>'original_event_id'=e.source_id AND f.seq>e.seq
    ORDER BY f.seq DESC LIMIT 1) completion ON true
  WHERE (:'day'='' OR booked_on>=:'day')
    AND (:'end'='' OR booked_on<=:'end')
    AND o->>'status' IN ('demo_booked','mcx_open','purchase_booked','gold_booked')
), state AS (
  SELECT l.source_id,l.line,l.booked_on,l.seq,x->>'booking_reference' reference,
    coalesce(change.peti,(x->>'peti')::int,0) peti,
    coalesce(fixing.premium,(x->>'signed_premium')::numeric,(x#>>'{pricing,terms,premium}')::numeric) premium,
    fixing.fixed_on premium_fixed_on,
    coalesce(f.rates,
      CASE WHEN (x->>'mcx') ~ '^[0-9]+(\.[0-9]+)?$' THEN to_jsonb(array_fill((x->>'mcx')::numeric,
           ARRAY[coalesce((x->>'fixed_peti')::int,change.peti,(x->>'peti')::int,1)]))
           WHEN x#>>'{pricing,terms,mcx}' IS NOT NULL THEN jsonb_build_array((x#>>'{pricing,terms,mcx}')::numeric)
           ELSE '[]'::jsonb END) rates,
    coalesce((x->>'gst_inclusive_price')::numeric,nullif(x#>>'{pricing,inclusive_rate}','')::numeric) inclusive_rate,
    x->>'party' party,coalesce(x#>>'{pricing,side}','sale') side,
    coalesce(x#>>'{pricing,metal}','silver') metal,
    x#>>'{pricing,purity}' purity,
    coalesce((x#>>'{pricing,kg}')::numeric,coalesce(change.peti,(x->>'peti')::int)*30) kg,
    CASE WHEN x#>>'{pricing,method}'='mcx' AND x#>>'{pricing,terms,mcx}' IS NULL
      THEN (x#>>'{pricing,kg}')::numeric ELSE 0 END mcx_kg,
    CASE WHEN x#>>'{pricing,method}'='mcx' AND x#>>'{pricing,terms,premium}' IS NULL
      THEN (x#>>'{pricing,kg}')::numeric ELSE 0 END premium_kg,
    CASE WHEN x->>'kind' IN ('GST_DIRECT','SPOT') OR x->>'status' IN ('purchase_booked','gold_booked') THEN 0
         ELSE (x->>'peti')::int-coalesce(f.fixed,(x->>'fixed_peti')::int,
           CASE WHEN x->>'kind' IN ('PREMIUM_MCX','MCX_FIRST') THEN (x->>'peti')::int ELSE 0 END) END mcx_left,
    CASE WHEN x->>'kind'='MCX_FIRST' AND NOT extra.premium THEN (x->>'peti')::int ELSE 0 END premium_left
  FROM lots l LEFT JOIN LATERAL (
    SELECT (o->>'fixed_peti')::int fixed,o->'rates_per_peti' rates FROM events WHERE o->>'original_event_id'=l.source_id
      AND coalesce((o->>'line')::int,0)=l.line AND seq>l.seq AND o->>'status'='demo_fixed'
    ORDER BY seq DESC LIMIT 1
  ) f ON true LEFT JOIN LATERAL (
    SELECT (o->>'peti')::int peti FROM events WHERE o->>'original_event_id'=l.source_id
      AND coalesce((o->>'line')::int,0)=l.line AND seq>l.seq AND o->>'status'='trial_modify'
    ORDER BY seq DESC LIMIT 1
  ) change ON true LEFT JOIN LATERAL (
    SELECT f.booked_on fixed_on,
      coalesce((f.o->>'signed_premium')::numeric,(f.o#>>'{pricing,terms,premium}')::numeric) premium
    FROM events f JOIN events original ON original.seq=l.seq AND original.source_id=l.source_id
    WHERE f.o->>'original_event_id'=l.source_id AND coalesce((f.o->>'line')::int,0)=l.line AND f.seq>l.seq
      AND (f.o->>'status'='premium_completed' OR
        (f.o->>'status' IN ('purchase_fixed','gold_fixed') AND original.o#>>'{pricing,terms,premium}' IS NULL
         AND f.o#>>'{pricing,terms,premium}' IS NOT NULL))
    ORDER BY f.seq DESC LIMIT 1
  ) fixing ON true CROSS JOIN LATERAL (
    SELECT count(*) FILTER (WHERE o->>'status'='trial_void')>0 void,
           count(*) FILTER (WHERE o->>'status'='premium_completed')>0 premium FROM events
    WHERE o->>'original_event_id'=l.source_id AND coalesce((o->>'line')::int,0)=l.line AND seq>l.seq
  ) extra WHERE NOT extra.void
    AND (:'party'='' OR x->>'party'=:'party')
    AND (:'metal'='' OR coalesce(x#>>'{pricing,metal}','silver')=:'metal')
), grouped AS (
  SELECT side,metal,party,count(*) lines,sum(kg) kg,sum(mcx_left) mcx_pending_peti,
         sum(premium_left) premium_pending_peti,sum(mcx_kg) mcx_pending_kg,sum(premium_kg) premium_pending_kg,
         count(*) FILTER(WHERE mcx_left>0 OR premium_left>0 OR mcx_kg>0 OR premium_kg>0) open_lines,
         json_agg(state ORDER BY booked_on,seq,line) bookings
  FROM state GROUP BY side,metal,party ORDER BY side,metal,party
) SELECT coalesce(json_agg(grouped),'[]') FROM grouped;
