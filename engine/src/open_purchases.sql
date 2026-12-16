WITH events AS (
  SELECT b.source_id,b.outcome o FROM booking_results b JOIN ledger_membership m USING(platform,event_key)
  WHERE b.platform=:'platform' AND m.book=:'book' AND (:'run'='' OR b.message->>'native_trial'=:'run')
)
SELECT coalesce(json_agg(json_build_array(source_id,o->'pricing')),'[]') FROM events a
WHERE o->>'status'='purchase_booked' AND o->>'party'=:'party'
  AND o#>>'{pricing,method}'='mcx' AND o#>>'{pricing,bill}'=''
  AND NOT EXISTS(SELECT 1 FROM events f WHERE f.o->>'original_event_id'=a.source_id
                 AND f.o->>'status' IN ('purchase_fixed','trial_void'));
