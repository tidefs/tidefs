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

(* The adapter serializes setters and RELEASE for one inode. Only a
   successful setter during that open lifetime guards subsequent closes. *)
Definition remember_atime (opened setter_succeeded already_protected : bool) :=
  if opened then orb setter_succeeded already_protected else false.

Definition release_atime (protected : bool) (atime close_time : nat) :=
  if protected then atime else close_time.

Theorem close_preserves_successful_explicit_atime protected atime close_time :
  release_atime (remember_atime true true protected) atime close_time = atime.
Proof. reflexivity. Qed.

Theorem failed_setter_does_not_change_release_policy protected :
  remember_atime true false protected = protected.
Proof. reflexivity. Qed.
