"""Sample app for Cairnex: sends logs, traces, and metrics with the standard
OpenTelemetry SDK. Run a Cairnex first (`cairnex dev`), then:

    pip install -r requirements.txt
    python app.py

Set OTEL_EXPORTER_OTLP_ENDPOINT to use another address (default
http://127.0.0.1:4318). If Cairnex has an API key, set
OTEL_EXPORTER_OTLP_HEADERS="x-api-key=YOUR_KEY".
"""
import os
import random
import time

from opentelemetry import metrics, trace
from opentelemetry.exporter.otlp.proto.http.log_exporter import OTLPLogExporter
from opentelemetry.exporter.otlp.proto.http.metric_exporter import OTLPMetricExporter
from opentelemetry.exporter.otlp.proto.http.trace_exporter import OTLPSpanExporter
from opentelemetry.logs import SeverityNumber
from opentelemetry.sdk.logs import LoggerProvider
from opentelemetry.sdk.logs.export import BatchLogRecordProcessor
from opentelemetry.sdk.metrics import MeterProvider
from opentelemetry.sdk.metrics.export import PeriodicExportingMetricReader
from opentelemetry.sdk.resources import Resource
from opentelemetry.sdk.trace import TracerProvider
from opentelemetry.sdk.trace.export import BatchSpanProcessor

os.environ.setdefault("OTEL_EXPORTER_OTLP_ENDPOINT", "http://127.0.0.1:4318")
resource = Resource.create({"service.name": "sample-app"})

tracer_provider = TracerProvider(resource=resource)
tracer_provider.add_span_processor(BatchSpanProcessor(OTLPSpanExporter()))
trace.set_tracer_provider(tracer_provider)

meter_provider = MeterProvider(
    resource=resource,
    metric_readers=[PeriodicExportingMetricReader(OTLPMetricExporter(), export_interval_millis=2000)],
)
metrics.set_meter_provider(meter_provider)

logger_provider = LoggerProvider(resource=resource)
logger_provider.add_log_record_processor(BatchLogRecordProcessor(OTLPLogExporter()))

tracer = trace.get_tracer("sample-app")
requests = metrics.get_meter("sample-app").create_counter("sample.requests", unit="1")
logger = logger_provider.get_logger("sample-app")


def log(severity, text):
    # Emitted inside a span, so the log carries that span's trace and span id.
    logger.emit(severity_number=severity, severity_text=severity.name, body=text)


for i in range(10):
    with tracer.start_as_current_span("GET /checkout") as span:
        span.set_attribute("http.route", "/checkout")
        requests.add(1)
        log(SeverityNumber.INFO, f"handling checkout {i}")
        with tracer.start_as_current_span("charge card"):
            time.sleep(random.uniform(0.01, 0.05))
            if i % 4 == 3:
                log(SeverityNumber.ERROR, f"card declined for order {i}")
    time.sleep(0.2)

# Flush everything before the process exits.
tracer_provider.shutdown()
meter_provider.shutdown()
logger_provider.shutdown()
print("sample-app: sent 10 requests worth of logs, traces, and metrics")
