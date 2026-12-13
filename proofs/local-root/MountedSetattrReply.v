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

(* On a writable Linux noatime mount the kernel has already suppressed
   read-atime updates. The shape alone cannot suppress an explicit setter. *)
Definition dispatch_as_read (atime_only linux_noatime read_only : bool) :=
  if linux_noatime then if read_only then atime_only else false else atime_only.

Theorem writable_linux_noatime_reaches_setattr atime_only :
  dispatch_as_read atime_only true false = false.
Proof. reflexivity. Qed.

Theorem read_only_atime_notification_stays_suppressed linux_noatime :
  dispatch_as_read true linux_noatime true = true.
Proof. destruct linux_noatime; reflexivity. Qed.
