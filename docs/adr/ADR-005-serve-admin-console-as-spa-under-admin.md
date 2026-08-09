# Serve Admin Console As SPA Under /admin

Revue Hub v0.2.0 serves the built Admin Console as a single-page application under `/admin`, while keeping management APIs under `/admin/api/*`. Non-API `/admin/*` paths return the React shell so links such as `/admin/models` and `/admin/request-logs` can be refreshed or shared without adding a separate frontend service. We considered serving only `/admin` as the browser entry point, but that would make navigation paths fragile and would not match the Admin Console Shell boundary.
