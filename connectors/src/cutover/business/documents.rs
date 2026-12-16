use super::{
    Check, Evidence, HashMap, HashSet, INVALID, NaiveDate, Object, Value, add, date, id, key,
};

const HEADER: &str = "Expected a unique posted domestic invoice or receipt with same-day terms, reviewed currency and date within cutoff.";
const ROW: &str = "A line or payment is missing a matching document, has a duplicate ID or exceeds the 10000-row limit.";
const TAX: &str = "VAT must match the reviewed company, direction and tax-exclusive percentage.";
const LINE: &str =
    "Check commercial quantities, discounts, line subtotals and VAT after currency rounding.";
const PAYMENT: &str = "Check unique payments, journal, positive allocation and payment date.";
const TOTAL: &str = "Document amounts, payment allocations and residual do not reconcile.";

struct Document<'a> {
    header: &'a Value,
    issued: NaiveDate,
    tax_use: &'static str,
    lines: u32,
    payments: u32,
    net: i128,
    tax: i128,
    paid: i128,
}

// Round a nonnegative fraction to the nearest currency step (ties upward).
// Cancel common factors before multiplying to keep decimal precision even
// for large unit prices and currencies that round in multiples of 0.05.
fn rounded(mut factors: [i128; 3], mut divisors: [i128; 2], step: i128) -> Check<i128> {
    for divisor in &mut divisors {
        for factor in &mut factors {
            let (mut a, mut b) = (*divisor, *factor);
            while b != 0 {
                (a, b) = (b, a % b);
            }
            *factor /= a;
            *divisor /= a;
        }
    }
    let n = factors
        .into_iter()
        .try_fold(1_i128, i128::checked_mul)
        .ok_or(INVALID)?;
    let d = divisors[0].checked_mul(divisors[1]).ok_or(INVALID)?;
    let increment = i128::from(n % d >= d - d / 2);
    (n / d + increment).checked_mul(step).ok_or(INVALID)
}

fn tax(data: &Evidence<'_>, field: &Value, rate: i128, usage: &str) -> Check {
    if field.is_null() || field == false || field == "" {
        return if rate == 0 { Ok(()) } else { Err(TAX) };
    }
    let item = &data.data["taxes"][id(field)?.to_string()];
    if id(&item["company_id"])? != data.company
        || item["amount_type"] != "percent"
        || item["price_include"] != false
        || item["include_base_amount"] != false
        || item["type_tax_use"] != usage
        || data.amount(&item["amount"])? != rate
    {
        return Err(TAX);
    }
    Ok(())
}

pub(super) fn check(data: &Evidence<'_>, aliases: &Object) -> Check {
    let currency = id(&data.data["currency"])?;
    let step = data.amount(&data.data["rounding"])?;
    if step <= 0 {
        return Err(HEADER);
    }
    let one = data.one();
    let hundred = 100 * one;
    let rows = |role: &str| data.rows(aliases[role].as_str().ok_or(HEADER)?);
    let mut docs = HashMap::new();
    for h in rows("headers")? {
        let issued = date(&h["date"])?;
        let tax_use = match h["kind"].as_str() {
            Some("out_invoice" | "out_receipt") => "sale",
            Some("in_invoice" | "in_receipt") => "purchase",
            _ => return Err(HEADER),
        };
        if h["state"] != "posted"
            || id(&h["currency"])? != currency
            || issued > data.cutoff
            || h["date"] != h["due"]
            || h["accounting_date"] != h["date"]
            || h["reference"].as_str().is_none_or(|s| s.trim().is_empty())
        {
            return Err(HEADER);
        }
        id(&h["journal"])?;
        id(&h["partner"])?;
        let doc = Document {
            header: h,
            issued,
            tax_use,
            lines: 0,
            payments: 0,
            net: 0,
            tax: 0,
            paid: 0,
        };
        if docs.insert(key(&h["document"])?, doc).is_some() {
            return Err(HEADER);
        }
    }
    let mut seen = HashSet::new();
    for row in rows("lines")? {
        let doc = docs.get_mut(key(&row["document"])?).ok_or(ROW)?;
        if !seen.insert(key(&row["id"])?) || doc.lines == 10000 {
            return Err(ROW);
        }
        doc.lines += 1;
        id(&row["account"])?;
        let qty = data.amount(&row["quantity"])?;
        let price = data.amount(&row["unit_price"])?;
        let discount = data.amount(&row["discount"])?;
        let rate = data.amount(&row["vat_rate"])?;
        if qty <= 0
            || price < 0
            || !(0..=hundred).contains(&discount)
            || rate < 0
            || row["label"].as_str().is_none_or(|s| s.trim().is_empty())
        {
            return Err(LINE);
        }
        tax(data, &row["tax_id"], rate, doc.tax_use)?;
        let net = rounded(
            [qty, price, hundred - discount],
            [one.checked_mul(step).ok_or(INVALID)?, hundred],
            step,
        )?;
        let vat = rounded([net, rate, 1], [hundred, step], step)?;
        if net != data.amount(&row["subtotal"])? || vat != data.amount(&row["tax"])? {
            return Err(LINE);
        }
        add(&mut doc.net, net)?;
        add(&mut doc.tax, vat)?;
    }
    seen.clear();
    for row in rows("payments")? {
        let doc = docs.get_mut(key(&row["document"])?).ok_or(ROW)?;
        if !seen.insert(key(&row["payment"])?) || doc.payments == 10000 {
            return Err(PAYMENT);
        }
        doc.payments += 1;
        id(&row["journal"])?;
        let amount = data.amount(&row["amount"])?;
        if amount <= 0 || !(doc.issued..=data.cutoff).contains(&date(&row["date"])?) {
            return Err(PAYMENT);
        }
        add(&mut doc.paid, amount)?;
    }
    for doc in docs.values() {
        let h = doc.header;
        let total = doc.net.checked_add(doc.tax).ok_or(INVALID)?;
        if doc.net <= 0
            || doc.net != data.amount(&h["subtotal"])?
            || doc.tax != data.amount(&h["tax"])?
            || total != data.amount(&h["total"])?
            || doc.paid > total
            || total - doc.paid != data.amount(&h["residual"])?
        {
            return Err(TOTAL);
        }
    }
    Ok(())
}
