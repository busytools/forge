---
name: forge-safety-critical-patterns
description: "Applies the NASA Power of 10 to code that must be verifiable - bounded loops, no recursion, checked returns, small functions - with a finding per violated rule. Use when the user says safety critical or high reliability, or when a diff touches financial or medical logic. Not for general security (forge-harden), not for the default code lens."
---

# forge-safety-critical-patterns

Not for forge-harden, the default code lens.

Board: the axis result.

The safety-critical reviewer agent is the default; this skill is the axis body it falls back to.

## Step 1

Check the code against the ten rules, one verdict per rule: applies, violated, or not applicable with the reason.

1. Control flow is simple: no goto, setjmp or longjmp, and no recursion without a termination proof.
2. Every loop has a bound a static check can prove; a read-until-sentinel loop is unbounded unless its bound is documented.
3. No heap allocation after initialization in a critical path.
4. No function runs past about one printed page.
5. Assertions are dense enough to state what each function assumes, with the boundary and invariant checks that matter.
6. Variables live in the smallest scope that uses them, and shared mutable state is absent.
7. Every non-void return is checked and every error path handled.
8. Metaprogramming is limited to constants and simple substitution; no macro changes logic.
9. Indirection is shallow: at most one dereference per expression, and no function pointers without a reason.
10. Warnings are enabled and clean, and static analysis runs without findings.

writes: the rule table.

## Step 2

Mark each violation with its line and the consequence on the input or call path that triggers it. Name where a rule was relaxed deliberately, and why.

writes: the findings.

## Step 3

Return the remediation per rule and a summary: suitable for the stated reliability class, or which rules block that judgment.

writes: the axis report.
