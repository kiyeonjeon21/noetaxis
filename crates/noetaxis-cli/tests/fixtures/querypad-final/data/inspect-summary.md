# QueryPad Inspection

Generated: 2026-12-17T14:04:09.682Z

## Tables (3)

### events
Rows: 10 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 10 |
| user_id | BIGINT | 0.0% | 5 |
| event_type | VARCHAR | 0.0% | 4 |

### payments
Rows: 8 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 8 |
| user_id | BIGINT | 0.0% | 3 |
| amount | DOUBLE | 0.0% | 8 |

### users
Rows: 5 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 5 |
| name | VARCHAR | 0.0% | 5 |
| plan | VARCHAR | 0.0% | 2 |

## Relationships (2)

| Foreign | References | Confidence | Cardinality | Overlap |
| --- | --- | --- | --- | --- |
| payments.user_id | users.id | 100% | many-to-one | 100% |
| events.user_id | users.id | 100% | many-to-one | 100% |

## Entities (3)

- Event (events) — belongs_to: User
- Payment (payments) — belongs_to: User
- User (users) — has_many: Payment, Event

## Next steps

- Review inferred relationships and entities, and adjust as needed.
- Reject or edit inferred joins in `.datactx/verdicts.json`; inspect/ask/explain honor it.
- Feed `.datactx/schema.json`, `relationships.json`, and `semantic-model.yaml` to an AI agent to reason about the dataset.
