`templates.ts` (the starter templates) is browser code: the UI builds a template and posts it as an ordinary create request, so
no daemon has it. Of `templates.test.ts` only "a fresh agent block's default chain validates against a live Claude catalogue" is
here (`src/api_pkg/workflows/templates_test.rs`); it needs no template. The other tests check the templates themselves:

- "every template starts disabled in the selected project and timezone"
- "every template validates with zero errors against catalogues shaped like a live host's and a pending one's"
- "FetchTickets searches, flattens descriptions, and stops when there is nothing"
- "MarkDone transitions what the agent fixed"
