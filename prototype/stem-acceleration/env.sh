#!/usr/bin/env bash

# Source this file to use the prototype-only OpenVINO installation.
prototype_root="$(cd "$(dirname "${BASH_SOURCE[0]}")" && pwd)"
runtime="$prototype_root/runtime"

export PATH="$runtime/usr/bin:$PATH"
export LD_LIBRARY_PATH="$runtime/usr/lib${LD_LIBRARY_PATH:+:$LD_LIBRARY_PATH}"
export PYTHONPATH="$runtime/usr/lib/python3.14/site-packages${PYTHONPATH:+:$PYTHONPATH}"
export OCL_ICD_VENDORS="$runtime/etc/OpenCL/vendors"
