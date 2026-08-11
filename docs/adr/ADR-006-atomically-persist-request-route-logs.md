# Atomically persist request and route attempt logs

Persist one Request Log and all of its Route Attempt Logs asynchronously as a single best-effort database transaction after the request outcome is known, without making the caller wait for logging. If any log write fails, roll back the complete log group, preserve the caller response, and emit safe internal error and metric signals; this accepts eventual visibility and possible loss of a whole log group while preventing a misleadingly incomplete attempt sequence.
