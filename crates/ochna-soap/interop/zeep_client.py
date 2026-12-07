#!/usr/bin/env python3
"""Interoperability check of the SOAP adapter with a third-party client (zeep).

Not part of the test suite (it needs a running server and `pip install zeep`).
Usage:

    python3 -m venv /tmp/venv && /tmp/venv/bin/pip install zeep
    OCHNA_URL=http://127.0.0.1:8080 OCHNA_TOKEN=<access token> /tmp/venv/bin/python zeep_client.py

The server needs a collection `article` with the fields title (string, NOT NULL),
body (text), views (integer, default 0), price (decimal), live (boolean),
published_at (timestamp) and meta (json). The script creates, reads, filters,
updates and deletes items over both the SOAP 1.1 and the SOAP 1.2 binding and
prints what it saw; it exits non-zero on the first unexpected result.
"""
import os
import sys

from requests import Session
from zeep import Client, Settings
from zeep.exceptions import Fault
from zeep.transports import Transport

URL = os.environ.get("OCHNA_URL", "http://127.0.0.1:8080").rstrip("/")
TOKEN = os.environ["OCHNA_TOKEN"]


def items(reply):
    """zeep unwraps a response with a single child: normalise to a list of items."""
    if isinstance(reply, list):
        return reply
    if not hasattr(reply, "item") and hasattr(reply, "id"):
        return [reply]
    return reply.item if isinstance(reply.item, list) else [reply.item]


def check(cond, what):
    if not cond:
        sys.exit(f"FAILED: {what}")
    print("ok:", what)


def run(client, binding):
    svc = client.bind("Ochna", binding)
    print("==", binding)
    created = svc.create_article(
        item=[
            {
                "title": 'Hello <SOAP> & "zeep"',
                "views": 3,
                "price": "12.50",
                "live": True,
                "published_at": "2026-01-02T03:04:05+00:00",
                "meta": '{"k":[1,2]}',
            },
            {"title": "second"},
        ]
    )
    rows = items(created)
    ids = [r.id for r in rows]
    check(len(rows) == 2 and rows[0].title == 'Hello <SOAP> & "zeep"', "create returns the typed items")
    check(str(rows[0].price) == "12.50" and rows[0].live is True and rows[1].views == 0, "decimal, boolean and default")

    listed = svc.list_article(sort=[{"field": "title", "desc": True}], totalCount=True, limit=1000)
    check(listed.totalCount >= 2, "list with total count")
    # the typed filter: each key once, like the JSON object it mirrors
    flt = {
        "views": {"_gte": 1},
        "_or": {"filter": [{"title": {"_icontains": "hello"}}, {"title": {"_in": {"value": ["second"]}}}]},
    }
    filtered = items(svc.list_article(filter=flt, fields={"field": ["title", "views"]}))
    check(all(r.views >= 1 for r in filtered), "typed filter with _or")

    got = items(svc.get_article(id=ids[0]))[0]
    check(got.meta == '{"k":[1,2]}', "json fields travel as JSON text")
    upd = items(svc.update_article(id=ids[0], data={"views": 99, "body": "now set"}))[0]
    check(upd.views == 99 and upd.body == "now set", "update")
    bulk = items(svc.bulkUpdate_article(keys={"key": ids}, data={"live": False}))
    check(len(bulk) == 2 and not any(r.live for r in bulk), "bulk update by keys")
    check(svc.delete_article(id=ids[0]) == 1, "delete returns the count")
    try:
        svc.get_article(id=ids[0])
        check(False, "a missing item is a fault")
    except Fault as e:
        names = {c.tag.split("}")[-1]: c.text for c in e.detail[0]}
        check(names["code"] == "not_found" and names["status"] == "404", f"fault {e.code}: {names['code']}")
    check(svc.bulkDelete_article(keys={"key": ids[1:]}) == 1, "bulk delete")


def main():
    session = Session()
    session.headers["Authorization"] = "Bearer " + TOKEN
    client = Client(
        URL + "/soap?wsdl", transport=Transport(session=session), settings=Settings(strict=True)
    )
    for binding in ("OchnaSoap11", "OchnaSoap12"):
        run(client, binding)
    print("all good")


main()
