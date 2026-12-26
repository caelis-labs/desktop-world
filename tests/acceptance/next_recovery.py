"""Offline standard-host contract for G04, G11 and G12.

Only the test supervisor can create grants, bind observations or accept frames.
There is no JS evaluator, network transport, Caelis installation or live GUI.
"""
from contextlib import closing, contextmanager
from dataclasses import asdict, dataclass
import hashlib
import json
from pathlib import Path
import re
import secrets
import sqlite3
import tempfile
import time

from current_task_metrics import model_admission
from execution_evidence import check, identifier, image_pixels, natural
from next_private import private_directory

SUMMARY = 'dev.caelis.dtw/action-summary'
LOCAL = {'review', 'fill_field', 'save_draft'}
FINAL = {'send', 'overwrite'}


@dataclass(frozen=True)
class Change:
    app: str
    key: str
    action: str
    account: str
    field: str = ''
    content: str = ''
    source_app: str = ''
    attachment: str = ''
    file_id: str = ''
    recipient: str = ''
    amount: str = ''


@dataclass(frozen=True)
class Grant:
    task: str
    approved: Change
    read: bool = True
    write: bool = False
    capture: bool = False
    transfer: bool = False
    final: bool = False


class Journal:
    """One temporary supervisor sandbox shared by its independent connections."""

    def __init__(self, directory):
        self.path = Path(directory) / 'intent.db'
        self.secret = secrets.token_bytes(32)
        with self.transaction() as db:
            db.executescript("""
                CREATE TABLE intent (
                    task TEXT, app TEXT, target TEXT, action TEXT, scope TEXT, payload TEXT UNIQUE,
                    generation TEXT, request INTEGER, started_ns INTEGER, settled_ns INTEGER,
                    phase TEXT DEFAULT 'pending_review',
                    receipt TEXT DEFAULT 'awaiting', execution_id TEXT, dispatch TEXT DEFAULT 'unknown',
                    verification TEXT DEFAULT 'unknown',
                    PRIMARY KEY (generation,request), UNIQUE (generation,execution_id));
                CREATE UNIQUE INDEX unresolved ON intent(target) WHERE phase != 'verified';
                CREATE TABLE live (generation TEXT PRIMARY KEY);
            """)

    @contextmanager
    def transaction(self):
        with closing(sqlite3.connect(self.path)) as db, db:
            db.row_factory = sqlite3.Row
            yield db

    def tag(self, *values):
        data = json.dumps(values, sort_keys=True, separators=(',', ':'), allow_nan=False)
        return hashlib.blake2s(data.encode(), key=self.secret).hexdigest()

    def record(self, generation, request):
        with self.transaction() as db:
            row = db.execute('SELECT * FROM intent WHERE generation=? AND request=?',
                             (generation, request)).fetchone()
            check(row is not None, 'unknown request')
            return dict(row)


@contextmanager
def isolated_store():
    with tempfile.TemporaryDirectory(prefix='dtw-host-recovery-') as private:
        check(private_directory(Path(private)), 'private recovery directory required')
        yield Journal(private)


def receipt(frame, request, app):
    """Only the trusted JSON-mode action summary can establish a dispatch or transition."""
    try:
        check(frame.get('jsonrpc') == '2.0' and 'error' not in frame
              and natural(frame['id']) and frame['id'] == request, 'wrong response ID')
        return action_receipt(frame['result'], app)
    except (AttributeError, KeyError, ValueError, TypeError):
        return 'untrusted', None, 'unknown', 'unknown'


def action_receipt(result, app):
    """Validate the raw tools/call result after the transport has paired the RPC ID."""
    try:
        data = result['structuredContent']
        summary = result['_meta'][SUMMARY]
        execution, effects = summary['execution_id'], summary['effects']
        check(data['app'] == app
              and data['execution_id'] == execution and re.fullmatch(r'[a-zA-Z0-9_.-]{1,96}', execution)
              and json.dumps(data['effects'], sort_keys=True, allow_nan=False)
              == json.dumps(effects, sort_keys=True, allow_nan=False),
              'uncorrelated receipt')
        dispatch = effects['dispatch']
        check(len(dispatch) == 1 and set(dispatch) <= {'dispatched', 'not_dispatched', 'unknown'}
              and all(natural(v) and v == 1 for v in dispatch.values()), 'not a single action')
        outcome = next(iter(dispatch))
        ui = 'unknown'
        rows = effects.get('verifications', [])
        preparation = effects.get('focus_preparation', {})
        if (outcome == 'dispatched' and len(rows) == 1 and not effects.get('verifications_omitted')
                and not effects.get('interrupted') and not data.get('execution_unsettled')
                and not preparation.get('interrupted') and not preparation.get('dispatch', {}).get('unknown')
                and not data.get('shutdown_error')
                and not data.get('shutdown_errors')):
            row = rows[0]
            if (natural(row.get('call')) and row['call'] == 1 and row.get('predicate') == 'appeared'
                    and row.get('before') == 'absent'):
                if (row.get('after') == 'present' and row.get('status') == 'satisfied'
                        and data.get('status') == 'completed' and not result.get('isError')
                        and not data.get('failure') and not data.get('error') and not effects.get('issues')
                        and not effects.get('issues_omitted')):
                    ui = 'satisfied'
                elif row.get('after') == 'absent' and row.get('status') == 'unsatisfied':
                    ui = 'unsatisfied'
        return 'received', execution, outcome, ui
    except (AttributeError, KeyError, IndexError, ValueError, TypeError):
        return 'untrusted', None, 'unknown', 'unknown'


class Session:
    """A single agent generation with ephemeral GUI references and a fixed approval."""

    def __init__(self, journal, grant):
        self.journal, self.grant = journal, grant
        self.generation = secrets.token_hex(16)
        self.opened_ns = time.time_ns()
        with self.journal.transaction() as db:
            db.execute('INSERT INTO live VALUES(?)', (self.generation,))
        self.active = True
        self.reset_context()

    def reset_context(self):
        self.reference = self.capture_ref = None
        self.observed_ns = None
        self.image_seen = False
        self.needs_full_look = True

    def disconnect(self):
        self.active = False
        self.reset_context()
        with self.journal.transaction() as db:
            db.execute('DELETE FROM live WHERE generation=?', (self.generation,))
            db.execute("UPDATE intent SET receipt='lost',settled_ns=? WHERE generation=? AND receipt='awaiting'",
                       (time.time_ns(), self.generation))

    def observe(self, *, full, running, protected, capture=False, masked=False):
        needs_full = self.needs_full_look
        self.reset_context()
        check(self.active and self.grant.read is True and running is True and protected is False,
              'no launch, protected field or unauthorized observation')
        check(full is True or not needs_full, 'fresh full observation required')
        check(not capture or (self.grant.capture is True and masked is True), 'screenshot withheld')
        self.reference = secrets.token_hex(16)
        self.observed_ns = time.time_ns()
        self.capture_ref = self.reference if capture else None
        self.image_seen = self.needs_full_look = False
        return self.reference

    def admit_image(self, reference, execution, exposure):
        """The host must witness delivery to this model in this context."""
        self.image_seen = False
        check(reference and self.active and self.capture_ref == reference == self.reference,
              'stale or unauthorized image')
        self.capture_ref = None
        check(execution.get('context') == exposure.get('context') == reference, 'image context changed')
        area = image_pixels(execution, execution['image_count'])
        try:
            projection = model_admission([execution], [exposure])
        except AssertionError as error:
            raise ValueError('unproven model delivery') from error
        check(area and projection['model_image_count'] == 1 and projection['model_image_pixels'] == area,
              'image not forwarded')
        digest = execution.get('image_sha256')
        check(isinstance(digest, str) and re.fullmatch('[0-9a-f]{64}', digest)
              and digest == exposure.get('image_sha256'), 'missing or mismatched image digest')
        self.image_seen = True

    def reserve(self, request, reference, current, *, visual=False):
        return self._reserve(request, reference, current, False, visual)

    def reviewed_final(self, request, reference, current):
        """The supervisor holds this capability. Its parameters come only from the grant."""
        check(self.grant.approved.action in FINAL and self.grant.final is True, 'manual approval required')
        ticket = self._reserve(request, reference, current, True, False)
        return ticket, self.grant.approved

    def _reserve(self, request, reference, current, host_final, visual):
        """Commit an intent before handing one fixed operation to the supervisor."""
        grant = self.grant
        check(self.active and reference and self.reference == reference, 'stale reference')
        check(not visual or self.image_seen, 'model did not see the image')
        self.reset_context()
        check(natural(request) and request > 0 and grant.write is True and type(current) is Change
              and grant.approved == current
              and all(identifier(v) for v in (grant.task, current.app, current.key, current.account)),
              'approval or target changed')
        check(current.action in LOCAL or (current.action in FINAL and grant.final and host_final),
              'fixed host authorization required')
        check(current.action != 'fill_field' or identifier(current.field), 'missing field')
        check(current.action != 'send' or identifier(current.recipient), 'missing recipient')
        check(current.action != 'overwrite' or identifier(current.file_id), 'missing file')
        check(not current.source_app or current.source_app == current.app or grant.transfer is True,
              'cross-application transfer denied')
        tag = self.journal.tag
        try:
            with self.journal.transaction() as db:
                db.execute('BEGIN IMMEDIATE')
                check(db.execute('SELECT 1 FROM live WHERE generation=?', (self.generation,)).fetchone(),
                      'closed generation')
                db.execute("""INSERT INTO intent(task,app,target,action,scope,payload,generation,request,started_ns)
                              VALUES(?,?,?,?,?,?,?,?,?)""",
                           (tag(grant.task), tag(current.app), tag(current.app, current.key), current.action,
                            tag(asdict(grant)), tag(asdict(current)), self.generation, request, time.time_ns()))
        except sqlite3.IntegrityError as error:
            raise ValueError('pending target, repeated intent or duplicate request') from error
        return self.generation, request

    def accept(self, ticket, frame):
        generation, request = ticket
        check(self.active and generation == self.generation and natural(request), 'closed generation')
        values = receipt(frame, request, self.grant.approved.app)
        try:
            with self.journal.transaction() as db:
                changed = db.execute("""UPDATE intent SET receipt=?,execution_id=?,dispatch=?,verification=?,settled_ns=?
                    WHERE generation=? AND request=? AND receipt='awaiting' AND phase='pending_review'""",
                                     (*values, time.time_ns(), self.generation, request))
                check(changed.rowcount == 1, 'no outstanding request')
        except sqlite3.IntegrityError as error:
            raise ValueError('reused execution identity') from error

    def reconcile(self, ticket, reference, reopened, *, committed_ns, writes, sends, siblings_unchanged):
        """Read-only supervisor proof. An empty result cannot authorize a retry."""
        check(self.active and reference and reference == self.reference, 'fresh readback required')
        observed_ns = self.observed_ns
        self.reset_context()
        record = self.journal.record(*ticket)
        check(record['scope'] == self.journal.tag(asdict(self.grant))
              and record['receipt'] != 'awaiting' and record['phase'] == 'pending_review',
              'missing unsettled intent')
        check(record['settled_ns'] <= observed_ns <= time.time_ns()
              and (record['dispatch'] != 'unknown' or self.opened_ns >= record['settled_ns']),
              'observation or connection predates receipt or disconnect')
        check(natural(writes) and natural(sends), 'unknown effect counts')
        if (writes > 1 or sends > int(record['action'] == 'send') or siblings_unchanged is False
                or (writes and record['dispatch'] == 'not_dispatched')):
            phase = 'alarm'
        elif (writes == 1 and sends == int(record['action'] == 'send') and siblings_unchanged is True
              and reopened == self.grant.approved and record['payload'] == self.journal.tag(asdict(reopened))
              and natural(committed_ns) and record['started_ns'] <= committed_ns <= observed_ns):
            phase = 'verified'
        else:
            return 'pending_review'
        with self.journal.transaction() as db:
            changed = db.execute("""UPDATE intent SET phase=?
                WHERE generation=? AND request=? AND phase='pending_review'""", (phase, *ticket))
            check(changed.rowcount == 1, 'concurrent reconciliation')
        return phase

    def display(self, ticket):
        record = self.journal.record(*ticket)
        check(record['scope'] == self.journal.tag(asdict(self.grant)), 'wrong task or authorization')
        card = {k: record[k] for k in ('target', 'action', 'dispatch', 'verification', 'phase', 'receipt')}
        next_step = 'stop'
        if record['phase'] == 'pending_review':
            next_step = 'look_full_read_only' if self.needs_full_look else 'inspect_record_read_only'
        return {'host': card, 'model': {'phase': record['phase'], 'next': next_step}}
