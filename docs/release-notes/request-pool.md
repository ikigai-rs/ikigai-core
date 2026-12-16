# Request limit

A root issue now permits 1,000,000 sub-requests by default, including cache hits.
Each sub-request costs one unit, including a cache hit; the root is free. A warm cache
can answer where a cold one is refused, never with a different answer. Clean reuse makes
the same trade for depth.

A request past the limit returns `OverBudget`. This changes behavior for larger resolution trees. Hosts
can choose a different limit with `Kernel::with_max_requests` and narrow individual runs with
`IssueContext::with_request_limit`. Context clones share a pool. There is no persisted state to
migrate. The new API is additive and patch-level; the default limit is a behavior change.

Cut retries share the pool. If a retry runs out, the last completed answer is returned
with its crossed-cut mark. Issuer wrappers must forward the run context through
`issue_in_context` to preserve the bound. Dropping the context restarts the count.

The pool is local to a kernel and is not sent to remote kernels. It bounds accepted requests,
not endpoint execution time or repeated attempts after a refusal.
