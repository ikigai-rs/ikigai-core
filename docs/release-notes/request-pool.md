# Request limit

A root issue now permits 1,000,000 sub-requests by default, including cache hits. A request
past the limit returns `OverBudget`. This changes behavior for larger resolution trees. Hosts
can choose a different limit with `Kernel::with_max_requests` and narrow individual runs with
`IssueContext::with_request_limit`. Context clones share a pool. There is no persisted state to
migrate. The new API is additive and patch-level; the default limit is a behavior change.

The pool is local to a kernel and is not sent to remote kernels. It bounds accepted requests,
not endpoint execution time or repeated attempts after a refusal.
