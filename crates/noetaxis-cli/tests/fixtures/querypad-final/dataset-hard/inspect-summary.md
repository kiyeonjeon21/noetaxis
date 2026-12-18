# QueryPad Inspection

Generated: 2026-12-17T14:04:10.741Z

## Tables (11)

### acct
Rows: 16 · Columns: 4

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 16 |
| cust_id | BIGINT | 0.0% | 13 |
| region_cd | VARCHAR | 0.0% | 4 |
| is_active | BOOLEAN | 0.0% | 2 |

### cust_master
Rows: 14 · Columns: 5

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 14 |
| nm | VARCHAR | 0.0% | 14 |
| plan_cd | VARCHAR | 0.0% | 3 |
| is_active | BOOLEAN | 0.0% | 2 |
| signed_on | DATE | 0.0% | 14 |

### inv
Rows: 20 · Columns: 6

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 20 |
| acct_id | BIGINT | 0.0% | 16 |
| net_amt | DOUBLE | 0.0% | 12 |
| amt_txt | VARCHAR | 0.0% | 13 |
| status | VARCHAR | 0.0% | 3 |
| issued_on | DATE | 0.0% | 20 |

### inv_line
Rows: 24 · Columns: 5

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 24 |
| inv_id | BIGINT | 0.0% | 19 |
| sku | VARCHAR | 0.0% | 6 |
| qty | BIGINT | 0.0% | 2 |
| unit_amt | DOUBLE | 0.0% | 6 |

### inv_staging
Rows: 5 · Columns: 6

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 5 |
| acct_id | BIGINT | 0.0% | 5 |
| net_amt | DOUBLE | 0.0% | 5 |
| amt_txt | VARCHAR | 0.0% | 5 |
| status | VARCHAR | 0.0% | 1 |
| issued_on | DATE | 0.0% | 5 |

### pay
Rows: 12 · Columns: 4

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 12 |
| inv_id | BIGINT | 0.0% | 12 |
| amt | DOUBLE | 0.0% | 8 |
| paid_on | DATE | 0.0% | 12 |

### plan_ref
Rows: 3 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| plan_cd | VARCHAR | 0.0% | 3 |
| nm | VARCHAR | 0.0% | 3 |
| mrr | BIGINT | 0.0% | 3 |

### prod
Rows: 6 · Columns: 5

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 6 |
| sku | VARCHAR | 0.0% | 6 |
| nm | VARCHAR | 0.0% | 6 |
| cat_id | BIGINT | 0.0% | 3 |
| list_amt | DOUBLE | 0.0% | 6 |

### prod_cat
Rows: 3 · Columns: 2

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 3 |
| nm | VARCHAR | 0.0% | 3 |

### region
Rows: 4 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| region_cd | VARCHAR | 0.0% | 4 |
| nm | VARCHAR | 0.0% | 4 |
| country | VARCHAR | 0.0% | 3 |

### tkt
Rows: 12 · Columns: 3

| Column | Type | Null | Distinct |
| --- | --- | --- | --- |
| id | BIGINT | 0.0% | 12 |
| cust_id | BIGINT | 0.0% | 7 |
| sev | VARCHAR | 0.0% | 3 |

## Relationships (10)

| Foreign | References | Confidence | Cardinality | Overlap |
| --- | --- | --- | --- | --- |
| inv.acct_id | acct.id | 100% | many-to-one | 100% |
| inv_line.inv_id | inv.id | 100% | many-to-one | 100% |
| cust_master.plan_cd | plan_ref.plan_cd | 100% | many-to-one | 100% |
| inv_line.sku | prod.sku | 100% | many-to-one | 100% |
| acct.region_cd | region.region_cd | 100% | many-to-one | 100% |
| inv_staging.acct_id | acct.id | 98% | one-to-one | 100% |
| pay.inv_id | inv.id | 98% | one-to-one | 100% |
| prod.cat_id | prod_cat.id | 92% | many-to-one | 100% |
| tkt.cust_id | cust_master.id | 92% | many-to-one | 100% |
| acct.cust_id | cust_master.id | 92% | many-to-one | 100% |

## Entities (11)

- Acct (acct) — belongs_to: Region, CustMaster; has_many: Inv; has_one: InvStaging
- CustMaster (cust_master) — belongs_to: PlanRef; has_many: Tkt, Acct
- Inv (inv) — belongs_to: Acct; has_many: InvLine; has_one: Pay
- InvLine (inv_line) — belongs_to: Inv, Prod
- InvStaging (inv_staging) — belongs_to: Acct
- Pay (pay) — belongs_to: Inv
- PlanRef (plan_ref) — has_many: CustMaster
- Prod (prod) — belongs_to: ProdCat; has_many: InvLine
- ProdCat (prod_cat) — has_many: Prod
- Region (region) — has_many: Acct
- Tkt (tkt) — belongs_to: CustMaster

## Next steps

- Review inferred relationships and entities, and adjust as needed.
- Reject or edit inferred joins in `.datactx/verdicts.json`; inspect/ask/explain honor it.
- Feed `.datactx/schema.json`, `relationships.json`, and `semantic-model.yaml` to an AI agent to reason about the dataset.
