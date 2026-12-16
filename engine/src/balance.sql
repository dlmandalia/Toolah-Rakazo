
    WITH ev AS (
      SELECT b.source_id,b.outcome o,m.seq FROM booking_results b JOIN ledger_membership m USING(platform,event_key)
      WHERE m.book=:'book' AND b.platform=:'platform' AND (:'run'='' OR b.message->>'native_trial'=:'run')
    ), lots AS (
      SELECT source_id, ord-1 AS line, x->>'party' AS party,(x->>'peti')::int qty,
       CASE WHEN x->>'kind' IN ('GST_DIRECT','SPOT') THEN (x->>'peti')::int
            ELSE coalesce((x->>'fixed_peti')::int,CASE WHEN x->>'kind' IN ('MCX_FIRST','PREMIUM_MCX') THEN (x->>'peti')::int ELSE 0 END) END initial_fixed
      FROM ev CROSS JOIN LATERAL jsonb_array_elements(coalesce(o->'bookings',jsonb_build_array(o))) WITH ORDINALITY a(x,ord)
      WHERE o->>'status' IN ('demo_booked','mcx_open')
    ), fixes AS (
      SELECT DISTINCT ON (o->>'original_event_id',coalesce((o->>'line')::int,0)) o->>'original_event_id' parent,
        coalesce((o->>'line')::int,0) line,(o->>'fixed_peti')::int fixed FROM ev
      WHERE o->>'status'='demo_fixed' ORDER BY o->>'original_event_id',coalesce((o->>'line')::int,0),seq DESC
    ), balances AS (SELECT party,qty,qty-coalesce(fixed,initial_fixed) pending FROM lots LEFT JOIN fixes ON source_id=parent AND lots.line=fixes.line
       WHERE NOT EXISTS(SELECT 1 FROM ev WHERE o->>'status'='trial_void' AND o->>'original_event_id'=lots.source_id AND coalesce((o->>'line')::int,0)=lots.line))
    SELECT json_build_object('lots',count(*),'qty',coalesce(sum(qty),0),'pending',coalesce(sum(pending),0),'valid',coalesce(bool_and(pending BETWEEN 0 AND qty),true)) FROM balances WHERE (:'party'='' OR party=:'party');
