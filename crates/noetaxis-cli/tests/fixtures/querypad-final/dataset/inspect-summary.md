# QueryPad Inspection

Generated: 2026-12-17T14:04:10.136Z

## Tables (7)

### categories
Rows: 2 · Columns: 2

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 2 |
| name | VARCHAR | 0.0% | 2 |

### customers
Rows: 12 · Columns: 4

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 12 |
| name | VARCHAR | 0.0% | 12 |
| plan | VARCHAR | 0.0% | 3 |
| signup_date | DATE | 0.0% | 12 |

### order_items
Rows: 16 · Columns: 4

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 16 |
| order_id | BIGINT | 0.0% | 11 |
| product_id | BIGINT | 0.0% | 4 |
| quantity | BIGINT | 0.0% | 4 |

### orders
Rows: 12 · Columns: 5

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 12 |
| customer_id | BIGINT | 0.0% | 9 |
| billing_region_id | BIGINT | 0.0% | 3 |
| shipping_region_id | BIGINT | 0.0% | 3 |
| ordered_on | DATE | 0.0% | 12 |

### products
Rows: 4 · Columns: 4

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 4 |
| name | VARCHAR | 0.0% | 4 |
| category_id | BIGINT | 0.0% | 2 |
| unit_price | DOUBLE | 0.0% | 4 |

### regions
Rows: 3 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 3 |
| name | VARCHAR | 0.0% | 3 |
| country | VARCHAR | 0.0% | 2 |

### support_tickets
Rows: 9 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 9 |
| customer_id | BIGINT | 0.0% | 7 |
| severity | VARCHAR | 0.0% | 3 |

## Relationships (7)

| Foreign | References | Confidence | Cardinality | Overlap |
| --- | --- | --- | --- | --- |
| order_items.product_id | products.id | 100% | many-to-one | 100% |
| products.category_id | categories.id | 100% | many-to-one | 100% |
| order_items.order_id | orders.id | 100% | many-to-one | 100% |
| orders.customer_id | customers.id | 100% | many-to-one | 100% |
| support_tickets.customer_id | customers.id | 100% | many-to-one | 100% |
| orders.billing_region_id | regions.id | 93% | many-to-one | 100% |
| orders.shipping_region_id | regions.id | 93% | many-to-one | 100% |

## Entities (7)

- Category (categories) — has_many: Product
- Customer (customers) — has_many: Order, SupportTicket
- OrderItem (order_items) — belongs_to: Product, Order
- Order (orders) — belongs_to: Customer, Region; has_many: OrderItem
- Product (products) — belongs_to: Category; has_many: OrderItem
- Region (regions) — has_many: Order
- SupportTicket (support_tickets) — belongs_to: Customer

## Next steps

- Review inferred relationships and entities, and adjust as needed.
- Reject or edit inferred joins in `.datactx/verdicts.json`; inspect/ask/explain honor it.
- Feed `.datactx/schema.json`, `relationships.json`, and `semantic-model.yaml` to an AI agent to reason about the dataset.
