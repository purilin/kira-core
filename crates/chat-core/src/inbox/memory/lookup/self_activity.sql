WITH terms AS (SELECT value AS term FROM json_each(?10)),
scoped AS (
    SELECT a.*, coalesce(source.payload ->> '$.actor',origin.payload ->> '$.actor') AS owner, coalesce(c.label,a.client_id) AS platform,
        CASE WHEN origin.client_id=a.client_id AND origin.account=a.account
             AND origin.payload ->> '$.conversation'=a.conversation
             THEN substr(origin.payload ->> '$.conversation_title',1,96) END AS title,
        substr(coalesce(source.payload ->> '$.actor_name',source.payload ->> '$.actor'),1,64) AS actor,
        CASE WHEN source.payload ->> '$.kind'='interaction'
             THEN coalesce(substr(source.payload ->> '$.content.label',1,64),'interaction') END AS interaction
    FROM experience_activity a
    JOIN events current ON current.seq=?1
    JOIN events origin ON origin.seq=a.turn_id
    LEFT JOIN events source ON source.seq=a.source_seq
    LEFT JOIN clients c ON c.id=a.client_id
    WHERE (?15 OR a.id>0) AND a.at_ms>=?2 AND (?3 IS NULL OR a.at_ms<?3) AND a.at_ms<=?4
      AND (?5 IS NULL OR a.client_id=?5 OR c.label=?5)
      AND (?6 IS NULL OR a.account=?6) AND (?7 IS NULL OR a.conversation=?7)
      AND (NOT ?8 OR (a.client_id,a.account,a.conversation)
           <>(current.client_id,current.account,current.payload ->> '$.conversation'))
      AND (NOT ?9 OR EXISTS (
          SELECT 1 FROM memory_identities here JOIN memory_identities linked USING(person_id)
          WHERE current.payload ->> '$.conversation_kind'='direct'
            AND (here.client_id,here.account,here.conversation,here.actor)
                =(current.client_id,current.account,current.payload ->> '$.conversation',current.payload ->> '$.actor')
            AND (linked.client_id,linked.account,linked.conversation,linked.actor)
                =(a.client_id,a.account,a.conversation,coalesce(source.payload ->> '$.actor',origin.payload ->> '$.actor'))
      ))
),
ranked AS (
    SELECT s.*, (SELECT count(*) FROM terms
        WHERE instr(lower(concat_ws(' ',s.kind,s.platform,s.conversation,s.title,s.actor,s.interaction)),terms.term)>0
    ) AS matches FROM scoped s
),
hits AS MATERIALIZED (
    SELECT * FROM ranked WHERE matches>0 OR NOT EXISTS (SELECT 1 FROM terms)
),
rooms AS (
    SELECT client_id,account,conversation,
        max(kind='viewed') AS viewed,max(kind='sent') AS spoke
    FROM hits GROUP BY client_id,account,conversation
),
page AS (
    SELECT * FROM hits
    WHERE ?11 IS NULL OR (matches,at_ms,id)<(?11,?12,?13)
    ORDER BY matches DESC,at_ms DESC,id DESC LIMIT ?14
)
SELECT
    (SELECT json_object(
        'groups_viewed',coalesce((SELECT sum(viewed) FROM rooms),0),
        'conversations_with_sends',coalesce((SELECT sum(spoke) FROM rooms),0),
        'messages_sent',count(*) FILTER (WHERE kind='sent'),
        'published',count(*) FILTER (WHERE kind='published'),
        'comments',count(*) FILTER (WHERE kind='commented'),
        'reactions',count(*) FILTER (WHERE kind='reacted')
    ) FROM hits),
    (SELECT json_group_array(json_object(
        'id',p.id,'client',p.client_id,'owner',p.owner,'origin',p.turn_id,'kind',p.kind,'at_ms',p.at_ms,'platform',p.platform,'account',p.account,
        'conversation',p.conversation,'title',p.title,'actor',p.actor,'interaction',p.interaction,
        'matches',p.matches,
        'messages',CASE WHEN p.kind='viewed' THEN (
            SELECT count(*) FROM turn_events t JOIN events e ON e.seq=t.event_seq
            WHERE t.turn_id=p.turn_id AND e.payload ->> '$.kind' IN ('message','message.edit','interaction')
        ) END,
        'delivery',CASE WHEN p.kind='viewed' THEN CASE
            WHEN EXISTS (SELECT 1 FROM self_activity sent
                WHERE sent.turn_id=p.turn_id AND sent.kind='sent'
                  AND (sent.client_id,sent.account,sent.conversation)=(p.client_id,p.account,p.conversation)
                  AND sent.at_ms<=?4) THEN 'confirmed_send'
            WHEN EXISTS (SELECT 1 FROM actions a WHERE a.event_seq=p.turn_id
                AND (a.payload ->> '$.client_id',a.payload ->> '$.account',a.payload ->> '$.conversation')
                    =(p.client_id,p.account,p.conversation)
                AND (a.payload ->> '$.tool' IS NULL OR a.payload ->> '$.activity_kind'='reacted')
                AND (a.status IN ('pending','in_flight','unknown')
                     OR (a.status='succeeded' AND a.completed_ms>?4))) THEN 'unconfirmed'
            ELSE 'no_message_sent' END END
    )) FROM page p)
