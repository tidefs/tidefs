(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.

(* One explicit SETATTR. The engine owns mutation and its admission; this
   models only the adapter's reply. A missing writeback inode can receive a
   late timestamp notification, but an I/O failure does not prove absence. *)
Inductive lookup := Live | Absent | LookupIo.
Inductive mutation := Applied (attributes : nat) | MutationIo.
Inductive reply := Attributes (value : nat) | Stale | IoError.

Definition respond (found : lookup) (late_timestamp : bool)
    (saved : nat) (outcome : mutation) : reply :=
  match found with
  | LookupIo => IoError
  | Absent => if late_timestamp then Attributes saved else Stale
  | Live =>
      match outcome with
      | Applied actual => Attributes actual
      | MutationIo => IoError
      end
  end.

Theorem explicit_timestamp_io_cannot_be_acknowledged :
  forall late saved, respond Live late saved MutationIo = IoError.
Proof. reflexivity. Qed.

Theorem lookup_io_cannot_be_a_late_timestamp :
  forall late saved outcome, respond LookupIo late saved outcome = IoError.
Proof. reflexivity. Qed.

Theorem live_success_returns_applied_attributes :
  forall late saved actual,
    respond Live late saved (Applied actual) = Attributes actual.
Proof. reflexivity. Qed.

Theorem missing_late_timestamp_is_the_only_fallback :
  forall found late saved outcome,
    found <> Live -> respond found late saved outcome = Attributes saved ->
    found = Absent /\ late = true.
Proof. destruct found, late; simpl; intros; try congruence; auto. Qed.

Print Assumptions explicit_timestamp_io_cannot_be_acknowledged.
Print Assumptions lookup_io_cannot_be_a_late_timestamp.
Print Assumptions live_success_returns_applied_attributes.
Print Assumptions missing_late_timestamp_is_the_only_fallback.

(* Local Linux reads handle access time separately. An explicit setter
   with mtime omitted cannot be classified as a read by its shape. *)
Definition dispatch_as_read (atime_only linux guest noatime read_only : bool) :=
  if linux then
    if read_only then atime_only else
    if guest then if noatime then false else atime_only else false
  else atime_only.

Theorem writable_local_linux_reaches_setattr atime_only noatime :
  dispatch_as_read atime_only true false noatime false = false.
Proof. reflexivity. Qed.

Theorem writable_linux_noatime_reaches_setattr atime_only guest :
  dispatch_as_read atime_only true guest true false = false.
Proof. destruct guest; reflexivity. Qed.

Theorem guest_with_read_atime_retains_classification atime_only :
  dispatch_as_read atime_only true true false false = atime_only.
Proof. reflexivity. Qed.

Theorem read_only_atime_notification_stays_suppressed linux guest noatime :
  dispatch_as_read true linux guest noatime true = true.
Proof. destruct linux; reflexivity. Qed.

(* FUSE open and release do not establish that the caller accessed data.
   Local Linux strictatime accepts only observed reads for this timestamp;
   other mount policies retain their existing handling. The engine is
   responsible for a successful read's ordinary timestamp update. *)
Inductive file_event := Open | ObservedRead | Release.

Definition may_record_atime (linux guest strict : bool) (event : file_event) :=
  match event with
  | ObservedRead => true
  | Open | Release => negb (andb linux (andb (negb guest) strict))
  end.

Definition file_atime linux guest strict event (old now : nat) :=
  if may_record_atime linux guest strict event then now else old.

Theorem local_linux_strict_open_and_close_preserve_atime old opened closed :
  file_atime true false true Release
    (file_atime true false true Open old opened) closed = old.
Proof. reflexivity. Qed.

Theorem local_linux_strict_observed_read_can_advance_atime old opened read closed :
  file_atime true false true Release
    (file_atime true false true ObservedRead
      (file_atime true false true Open old opened) read) closed = read.
Proof. reflexivity. Qed.

Print Assumptions local_linux_strict_open_and_close_preserve_atime.
Print Assumptions local_linux_strict_observed_read_can_advance_atime.

(* The current READ flag governs the access effect on both a cache hit and
   an engine read. Neither the flags at OPEN nor the data source decide it.
   This models requests visible to FUSE, not kernel-only accesses. *)
Definition observed_read_records_atime (local_linux_strict noatime : bool) :=
  negb (andb local_linux_strict noatime).

Definition observed_read (local_linux_strict noatime : bool)
    (old now : nat) (result : option nat) :=
  (result, match result with
           | Some _ => if observed_read_records_atime local_linux_strict noatime
                       then now else old
           | None => old
           end).

Theorem observed_noatime_preserves_result_and_timestamp old now result :
  observed_read true true old now result = (result, old).
Proof. destruct result; reflexivity. Qed.

Theorem clearing_noatime_restores_observed_read_atime old first second bytes :
  observed_read true false
    (snd (observed_read true true old first (Some bytes))) second (Some bytes)
    = (Some bytes, second).
Proof. reflexivity. Qed.

Theorem observed_read_other_carriers_unchanged noatime old now result :
  observed_read false noatime old now result = observed_read false false old now result.
Proof. reflexivity. Qed.

Print Assumptions observed_noatime_preserves_result_and_timestamp.
Print Assumptions clearing_noatime_restores_observed_read_atime.
Print Assumptions observed_read_other_carriers_unchanged.
