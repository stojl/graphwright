"""Standalone probes for the related-projects research. Run with Python 3.12."""
import asyncio
from collections import Counter
import json
from importlib.resources import files
from math import isclose
from pathlib import Path
import tempfile
from concurrent.futures import ThreadPoolExecutor
from threading import Event

import lifelib
import modelx as mx
import panel as pn
import param
from bokeh.models import ColumnDataSource
from bokeh.plotting import figure
from loman import Computation, States


DEFAULTS = {
    "budget": 100,
    "companies": {
        "atlas": {"code": "atlas", "groups": {
            "field": {"headcount": 3, "department": "operations"},
            "office": {"headcount": 2, "department": "support"},
        }},
        "northwind": {"code": "northwind", "groups": {
            "lab": {"headcount": 4, "department": "research"},
        }},
    },
}


class Plan(param.Parameterized):
    budget = param.Integer(default=100, bounds=(1, 1000))


class Company(param.Parameterized):
    code = param.String()
    refresh = param.Event()


class Group(param.Parameterized):
    headcount = param.Integer(bounds=(0, 1000))
    department = param.String()


class SelectedGroup(param.Parameterized):
    child = param.ClassSelector(class_=Group)

    def __init__(self, **params):
        self.observed = []
        super().__init__(**params)

    @param.depends("child.headcount", watch=True)
    def on_headcount(self):
        self.observed.append(self.child.headcount)


def department_choices(code):
    return {
        "atlas": ["operations", "support"],
        "northwind": ["research", "support"],
        "other": ["legal"],
    }[code]


class Directory:
    """A mock service whose latency and failure the caller controls per request."""

    def __init__(self):
        self.started = asyncio.Queue()

    async def fetch(self, code):
        reply = asyncio.get_running_loop().create_future()
        self.started.put_nowait((code, reply))
        return await reply


class CompanyCard:
    def __init__(self, code, groups, plan, fetch):
        self.company = Company(code=code)
        self.groups = {key: Group(**values) for key, values in groups.items()}
        self.rows = {}
        self.selectors = {}
        self.group_watches = {}
        self.on_groups_changed = lambda: None
        self.version = 0
        self.options = None
        self.settled = asyncio.Queue()
        self.status = pn.pane.Str("missing", height=30)
        self.body = pn.Column()
        self.fetch = fetch
        self.plan = plan
        self.card = pn.Column(
            pn.widgets.TextInput.from_param(self.company.param.code),
            pn.widgets.Button.from_param(self.company.param.refresh),
            self.status,
            self.body,
        )
        self.company.param.watch(self.changed, ["code", "refresh"])
        self.show_groups()

    def changed(self, *_):
        self.version += 1
        self.status.object = "loading"
        self.options = None
        self.update_selectors()
        return asyncio.create_task(self.load(self.company.code, self.version))

    async def load(self, code, version):
        try:
            options = await self.fetch(code)
        except RuntimeError as error:
            if version == self.version:
                self.status.object = str(error)
        else:
            if version == self.version:
                self.status.object = "ready"
                self.options = options
                self.update_selectors()
        finally:
            self.settled.put_nowait(version)

    def update_selectors(self):
        for key, picker in self.selectors.items():
            selected = self.groups[key].department
            choices = self.options or []
            # Require an explicit selection. Keep the saved ID in the widget even
            # when it is invalid for the current directory response.
            labels = {choice: choice for choice in choices}
            if selected not in choices:
                suffix = " (unavailable)" if self.options is not None else ""
                labels[f"{selected}{suffix}"] = selected
            with param.parameterized.batch_call_watchers(picker):
                picker.options = labels
                picker.value = selected
                picker.disabled = not choices

    def show_groups(self):
        for key in list(self.rows.keys() - self.groups.keys()):
            group, watchers = self.group_watches.pop(key)
            for watcher in watchers:
                group.param.unwatch(watcher)
            del self.rows[key]
            del self.selectors[key]
        for key, group in self.groups.items():
            if key in self.rows:
                continue
            picker = pn.widgets.Select(name="Department", options=[group.department])
            picker.param.watch(lambda e, g=group: setattr(g, "department", e.new), "value")
            self.group_watches[key] = (group, [
                group.param.watch(lambda _: self.update_selectors(), "department"),
                group.param.watch(lambda _: self.on_groups_changed(), "headcount"),
            ])
            self.selectors[key] = picker
            allocation = pn.bind(lambda budget, count: f"Allocation {budget * count}",
                                 self.plan.param.budget, group.param.headcount)
            self.rows[key] = pn.Row(
                pn.widgets.IntInput.from_param(group.param.headcount), picker, allocation
            )
        self.body[:] = [self.rows[key] for key in self.groups]
        self.update_selectors()
        self.on_groups_changed()

    def save(self):
        return {
            "code": self.company.code,
            "groups": {key: {"headcount": group.headcount, "department": group.department}
                       for key, group in self.groups.items()},
        }


def total(plan, cards):
    return plan.budget * sum(group.headcount for card in cards.values()
                             for group in card.groups.values())


def make_panel(data, fetch, layout=pn.Column):
    plan = Plan(budget=data["budget"])
    cards = {key: CompanyCard(values["code"], values["groups"], plan, fetch)
             for key, values in data["companies"].items()}
    budget = pn.widgets.IntInput.from_param(plan.param.budget)
    mirror = pn.widgets.IntSlider.from_param(plan.param.budget)
    summary = pn.pane.Str()
    series = ColumnDataSource(data={"company": [], "allocation": []})
    plot = figure(x_range=list(cards), width=300, height=180)
    plot.vbar(x="company", top="allocation", source=series, width=0.6)

    # Membership and headcount changes need application coordination because
    # the aggregate spans a dynamic collection of objects.
    def refresh_summary(*_):
        summary.object = f"Total {total(plan, cards)}"
        series.data = {
            "company": list(cards),
            "allocation": [total(plan, {key: card}) for key, card in cards.items()],
        }

    plan.param.watch(refresh_summary, "budget")
    for card in cards.values():
        card.on_groups_changed = refresh_summary
    refresh_summary()
    report = pn.pane.Str("No report")
    report_started, report_release = asyncio.Event(), asyncio.Event()

    async def make_report():
        captured_total = total(plan, cards)
        report_started.set()
        await report_release.wait()
        report.object = f"Report {captured_total}"

    request = pn.widgets.Button(name="Request report")
    request.on_click(lambda _: asyncio.create_task(make_report()))
    root = layout(pn.Column(budget, mirror, summary, plot, request, report),
                  *(card.card for card in cards.values()))
    return plan, cards, budget, mirror, summary, request, report, report_started, report_release, root


async def panel_probe():
    async def next_call(code):
        actual, reply = await asyncio.wait_for(directory.started.get(), timeout=2)
        assert actual == code, (actual, code)
        return reply

    directory = Directory()
    plan, cards, budget, mirror, summary, request, report, started, release, root = (
        make_panel(DEFAULTS, directory.fetch)
    )
    atlas, northwind = cards.values()
    assert len(root.objects) == 3 and budget.value == mirror.value == 100
    field = atlas.selectors["field"]
    assert field.value == "operations" and field.disabled
    atlas.company.param.trigger("refresh")
    northwind.company.param.trigger("refresh")
    atlas_reply = await next_call("atlas")
    northwind_reply = await next_call("northwind")
    atlas_reply.set_result(department_choices("atlas"))
    await asyncio.wait_for(atlas.settled.get(), timeout=2)
    assert not field.disabled and field.value == "operations"
    budget.value = 110
    assert mirror.value == 110 and not field.disabled and summary.object == "Total 990"
    assert not northwind_reply.done()
    northwind_reply.set_result(department_choices("northwind"))
    await asyncio.wait_for(northwind.settled.get(), timeout=2)

    original_row = atlas.rows["field"]
    atlas.groups["temp"] = Group(headcount=1, department="support")
    atlas.groups = dict(reversed(list(atlas.groups.items())))
    del atlas.groups["office"]
    atlas.show_groups()
    assert atlas.body.objects == [atlas.rows["temp"], original_row]
    assert atlas.selectors["field"] is field and summary.object == "Total 880"

    atlas.company.code = "northwind"
    old = await next_call("northwind")
    assert field.value == "operations" and field.disabled
    atlas.company.code = "other"
    last = await next_call("other")
    last.set_exception(RuntimeError("directory offline"))
    await asyncio.wait_for(atlas.settled.get(), timeout=2)
    old.set_result(department_choices("northwind"))
    await asyncio.wait_for(atlas.settled.get(), timeout=2)
    assert atlas.status.object == "directory offline" and field.disabled
    assert atlas.groups["field"].department == "operations"
    atlas.company.param.trigger("refresh")
    retry = await next_call("other")
    retry.set_result(department_choices("other"))
    await asyncio.wait_for(atlas.settled.get(), timeout=2)
    assert not field.disabled and field.value == "operations"
    assert field.options["operations (unavailable)"] == "operations"

    request.clicks += 1
    await asyncio.wait_for(started.wait(), timeout=2)
    mirror.value = 120
    release.set()
    await asyncio.sleep(0)
    assert report.object == "Report 880" and summary.object == "Total 960"

    payload = json.dumps({"budget": plan.budget,
                          "companies": {key: card.save() for key, card in cards.items()}})
    restored = make_panel(json.loads(payload), directory.fetch, pn.Row)
    assert restored[2].value == restored[3].value == 120
    assert list(restored[1]["atlas"].groups) == ["temp", "field"]
    assert restored[1]["atlas"].selectors["field"].disabled
    assert restored[1]["atlas"].selectors["field"].value == "operations"
    assert isinstance(restored[-1], pn.Row)
    for view in (root, restored[-1]):
        bokeh_root = view.get_root()
        assert any(source.data["allocation"] == [480, 480]
                   for source in bokeh_root.select({"type": ColumnDataSource})
                   if "allocation" in source.data)
    print("Panel: mirrors, keyed rows, ready across unrelated edit, cheap while held, "
          "pending/failure/retry, stale guard, capture, two layouts and restore")


def param_probe():
    plan = Plan()
    calls = []

    def project(budget):
        calls.append(budget)
        return 2 * budget

    bound = param.bind(project, plan.param.budget)
    expr = plan.param.budget.rx().rx.pipe(project)
    assert bound() == bound() == 200 and calls == [100, 100]
    calls.clear()
    assert expr.rx.value == expr.rx.value == 200 and calls == [100]
    events = []
    plan.param.watch(lambda e: events.append(e.new), "budget")
    try:
        with param.parameterized.batch_call_watchers(plan):
            plan.budget = 120
            assert expr.rx.value == 240 and not events
            plan.budget = 130
            raise RuntimeError("interrupt writes")
    except RuntimeError:
        pass
    assert plan.budget == 130 and events == [130]

    first, second = Group(headcount=1), Group(headcount=3)
    selected = SelectedGroup(child=first)
    first.headcount = 2
    selected.child = second
    first.headcount = 4
    second.headcount = 5
    assert selected.observed == [2, 3, 5]

    def fail(_):
        raise RuntimeError("callback failed")

    plan.param.watch(fail, "budget")
    plan.param.watch(lambda e: events.append(e.new * 10), "budget", precedence=1)
    try:
        plan.budget = 140
    except RuntimeError as error:
        assert str(error) == "callback failed"
    else:
        raise AssertionError("expected observer exception")
    assert plan.budget == 140 and events == [130, 140]
    print("Param: bind called twice, rx reused clean value, batch flushed without rollback, "
          "nested watch rebound and failing callback interrupted dispatch")


def modelx_probe():
    model = mx.new_model()
    root = model.new_space("Workforce")
    root.budget = 100
    root.structure = {key: list(v["groups"]) for key, v in DEFAULTS["companies"].items()}
    company = root.new_space("Company")
    company.parameters = ("company_key",)
    company.choices_for = department_choices
    group = company.new_space("Group")
    group.parameters = ("group_key",)
    group.shared = root

    @mx.defcells(space=company)
    def choices():
        return choices_for(code())

    @mx.defcells(space=company)
    def code():
        return company_key

    @mx.defcells(space=group)
    def headcount():
        return 1

    @mx.defcells(space=group)
    def department():
        return "unassigned"

    @mx.defcells(space=group)
    def allocation():
        return headcount() * shared.budget

    @mx.defcells(space=root)
    def total():
        return sum(Company[c].Group[g].allocation()
                   for c, groups in structure.items() for g in groups)

    for c, data in DEFAULTS["companies"].items():
        for key, values in data["groups"].items():
            instance = company[c].Group[key]
            instance.headcount[()] = values["headcount"]
            instance.department[()] = values["department"]
    atlas = company["atlas"]
    field = atlas.Group["field"]
    initial_choices = atlas.choices()
    assert root.total() == 900 and field.allocation() == 300
    root.budget = 110
    assert atlas.choices() is initial_choices and root.total() == 990
    root.structure = {"atlas": ["temp", "field"], "northwind": ["lab"]}
    assert atlas.Group["field"] is field
    assert field.department() == "operations" and root.total() == 880
    atlas.code[()] = "other"
    assert atlas.choices() == ["legal"] and field.department() == "operations"
    assert field.allocation.preds() and field.allocation.precedents()
    with tempfile.TemporaryDirectory() as directory:
        path = Path(directory) / "model"
        mx.write_model(model, path)
        model.close()
        restored = mx.read_model(path)
        root = restored.Workforce
        assert root.budget == 110 and root.structure["atlas"] == ["temp", "field"]
        assert len(root.total) == 0  # evaluated cells start cold
        assert root.Company["atlas"].Group["field"].headcount() == 3
        assert root.Company["atlas"].Group["field"].department() == "operations"
        assert root.total() == 880
        restored.close()
    print("modelx: nested argument identity, per-cell reuse, numeric invalidation, "
          "serialized overrides with cold calculated cells")


def lifelib_probe():
    path = files(lifelib) / "libraries/appliedlife/IntegratedLife"
    model = mx.read_model(path)
    try:
        projection = model.Run[1].GMXB
        assert projection.run_id == 1
        assert (str(projection.asmp_id()), str(projection.date_id())) == ("202312", "202312")
        result = projection.result_pv()
        assert result.shape == (800, 9)
        assert list(result.index.names) == ["point_id", "scen"]
        assert isclose(result.iloc[0]["Net Cashflow"], 6097680.450627625, rel_tol=1e-8)
        assert projection.pv_net_cf.preds()
    finally:
        model.close()
    print("lifelib: IntegratedLife Run[1].GMXB, 800 model point/scenario rows, "
          "9 result columns, cash-flow predecessors available")


def loman_probe():
    # Keep mutable graph writes on the owner thread. Wait on a graph call in a
    # separate thread only to see whether its independent nodes can run.
    with ThreadPoolExecutor(2) as workers, ThreadPoolExecutor(1) as driver:
        computation = Computation(default_executor=workers)
        calls = Counter()
        directory_started, release, cheap_ready = Event(), Event(), Event()

        def choices(code):
            calls["choices"] += 1
            directory_started.set()
            assert release.wait(2)
            if code == "fail":
                raise RuntimeError("directory offline")
            return department_choices(code)

        def allocation(budget, count):
            cheap_ready.set()
            return budget * count

        computation.add_node("code", value="atlas")
        computation.add_node("budget", value=100)
        computation.add_node("count", value=3)
        computation.add_node("choices", choices)
        computation.add_node("allocation", allocation)
        completed = driver.submit(computation.compute, ["choices", "allocation"])
        try:
            assert directory_started.wait(2) and cheap_ready.wait(2)
            assert not completed.done()
        finally:
            release.set()
        completed.result(timeout=2)
        assert computation.value("allocation") == 300
        computation.insert("budget", 110)
        assert computation.state("choices") == States.UPTODATE
        computation.compute("allocation")
        assert computation.value("allocation") == 330 and calls["choices"] == 1
        computation.insert("code", "fail")
        computation.compute("choices")
        assert computation.state("choices") == States.ERROR
        computation.insert("code", "northwind")
        computation.compute("choices")
        assert computation.value("choices") == ["research", "support"]
    print("Loman: executor ran a cheap sibling while acquisition was held, owner call "
          "waited, unrelated insert kept choices up to date, retry recovered")


if __name__ == "__main__":
    param_probe()
    asyncio.run(panel_probe())
    modelx_probe()
    lifelib_probe()
    loman_probe()
