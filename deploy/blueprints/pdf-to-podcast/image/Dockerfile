# The pdf-to-podcast blueprint's app and worker image, with its chat client's 150-second limit per request raised
# to 900, the gateway's 300 seconds' wait for a slot and 600 for the answer. A whole document's outline and
# dialogue take longer than 150 seconds on a busy or slow engine, and the pipeline then fails.
# docker build -t l8s-bp-pdf-to-podcast deploy/blueprints/pdf-to-podcast/image
FROM docker.io/amdenterpriseai/image-aimsb-pdf-to-podcast-application:0.3.0@sha256:7ad08461b24d798380cbf783470d14530022f0bdf5e77780197aacaf53ef9df0
SHELL ["/bin/bash", "-euo", "pipefail", "-c"]
RUN sed -i 's/^    timeout: float = 150\.0$/    timeout: float = 900.0/' /app/agent/chat_llm.py \
  && grep -qx '    timeout: float = 900.0' /app/agent/chat_llm.py
