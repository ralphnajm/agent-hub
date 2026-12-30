#!/usr/bin/env python3
"""Writes what the app announces to assistive technology into a file, a line each
("polite Deleted update"), for a check-ui step: run it in the background with the file."""

import sys

import gi

gi.require_version("Atspi", "2.0")
from gi.repository import Atspi, GLib  # noqa: E402

out = open(sys.argv[1], "a", buffering=1)


def heard(event):
    how = {1: "polite", 2: "assertive"}.get(event.detail1, "off")
    out.write(f"{how} {event.any_data}\n")


Atspi.init()
listener = Atspi.EventListener.new(heard)
listener.register("object:announcement")
# Never outlives a run that ends without stopping it.
GLib.timeout_add_seconds(600, Atspi.event_quit)
Atspi.event_main()
