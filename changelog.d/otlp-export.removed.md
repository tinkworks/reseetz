- The option `--otlp-endpoint`, with the build features `otel` and `full`. Only the removed commands had
  traces to export. The option is now refused as an unknown argument, and when
  `OTEL_EXPORTER_OTLP_ENDPOINT` is set, `reseetz proxy` logs a warning that it exports no traces.
