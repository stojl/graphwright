# Independent base R reference for annual payments with escalation and
# year-end discounting. Use the geometric series rather than building cash flows.
annuity <- function(payment, years, inflation, discount) {
    growth <- (1 + inflation) / (1 + discount)
    factor <- if (growth == 1) years else (1 - growth ^ years) / (1 - growth)
    payment * factor / (1 + discount)
}

payments <- rep(c(85000, 85700, 86400), 2)
terms <- rep(10:12, 2)
value <- function(rate) sum(annuity(payments, terms, 0.02, rate))
adjusted <- payments
adjusted[1] <- 120000
reference <- c(
    base = value(0.05),
    stress = value(0.035),
    low_discount = value(0.04),
    high_discount = value(0.06),
    expanded = sum(annuity(c(adjusted, 55000), c(terms, 25), 0.02, 0.05)),
    equal_rates = value(0.02),
    empty = sum(annuity(numeric(), numeric(), 0.02, 0.05))
)
for (name in names(reference)) {
    cat(sprintf("%s\t%.10f\n", name, reference[[name]]))
}
