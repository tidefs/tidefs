(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Section Receive.
Context {root object : Type}.
Variable needs : root -> list object.
Variable durable : object -> Prop.
Definition readable r := Forall durable (needs r).
(* The Pool's atomic selector and the staging directory rename are the two
   publication boundaries. A prepared candidate is not an openable target. *)
Inductive finish (old : option root) (candidate : root) : option root -> bool -> Prop :=
| BeforeSelection : finish old candidate old false
| AfterSelection : readable candidate -> finish old candidate (Some candidate) false
| Ack : readable candidate -> finish old candidate (Some candidate) true.
Theorem ack_selects_readable old r opened : finish old r opened true -> opened = Some r /\ readable r.
Proof. intro H; inversion H; auto. Qed.
Theorem interrupted_keeps_complete_view old r opened :
  finish old r opened false -> opened = old \/ (opened = Some r /\ readable r).
Proof. intro H; inversion H; auto. Qed.
End Receive.

(* Both receive forms need an exclusive guard on the destination parent
   before they may inspect staging or write a selected target. A refused
   attempt cannot clear the incumbent's staging. Closing the guard does
   not itself select a root. *)
Section Custody.
Context {stage : Type}.
Inductive request := Full | Incremental.
Definition admit (_ : request) (held : bool) (staged : stage) :=
  if held then (false, staged) else (true, staged).

Theorem held_receive_preserves_staging kind (staged : stage) :
  admit kind true staged = (false, staged).
Proof. reflexivity. Qed.

Theorem free_parent_admits_both_forms kind (staged : stage) :
  admit kind false staged = (true, staged).
Proof. reflexivity. Qed.
End Custody.

Print Assumptions held_receive_preserves_staging.
Print Assumptions free_parent_admits_both_forms.

(* Occupancy is tested by the atomic publication operation, not by an
   earlier path lookup. An entry need not resolve to an openable root. *)
Definition publish_no_replace {entry : Type} (present : option entry) (staged : entry) :=
  match present with
  | Some incumbent => (Some incumbent, false)
  | None => (Some staged, true)
  end.

Theorem occupied_destination_is_preserved {entry : Type} (incumbent staged : entry) :
  publish_no_replace (Some incumbent) staged = (Some incumbent, false).
Proof. reflexivity. Qed.

Theorem successful_publication_requires_absence {entry : Type} (present : option entry) staged :
  publish_no_replace present staged = (Some staged, true) -> present = None.
Proof. destruct present; cbn; congruence. Qed.

Print Assumptions occupied_destination_is_preserved.
Print Assumptions successful_publication_requires_absence.

(* Resume selects the directory entry itself, not the object reached by
   following a link. Refusal authorizes neither checkpoint I/O nor cleanup. *)
Inductive staging_entry := Absent | Directory | Other.
Inductive staging_action := StartFresh | ReadCheckpoint | Refuse.

Definition staging_admission entry :=
  match entry with
  | Absent => StartFresh
  | Directory => ReadCheckpoint
  | Other => Refuse
  end.

Theorem only_directory_admits_checkpoint entry :
  staging_admission entry = ReadCheckpoint <-> entry = Directory.
Proof. destruct entry; simpl; intuition discriminate. Qed.

Theorem unexpected_staging_refuses : staging_admission Other = Refuse.
Proof. reflexivity. Qed.

Print Assumptions only_directory_admits_checkpoint.
Print Assumptions unexpected_staging_refuses.

(* Rename is the visibility boundary. A failed parent sync changes the
   receipt, not the namespace that the caller can presently observe. *)
Inductive receive_receipt := NotPublished | PublishedSyncUnconfirmed | Confirmed.

Definition receive_receipt_after_rename (renamed synced : bool) :=
  match renamed, synced with
  | false, _ => NotPublished
  | true, false => PublishedSyncUnconfirmed
  | true, true => Confirmed
  end.

Theorem failed_parent_sync_reports_publication_without_confirmation :
  receive_receipt_after_rename true false = PublishedSyncUnconfirmed.
Proof. reflexivity. Qed.

Theorem confirmed_receipt_requires_rename_and_sync renamed synced :
  receive_receipt_after_rename renamed synced = Confirmed -> renamed = true /\ synced = true.
Proof. destruct renamed, synced; simpl; intuition discriminate. Qed.

Print Assumptions failed_parent_sync_reports_publication_without_confirmation.
Print Assumptions confirmed_receipt_requires_rename_and_sync.

(* An existing directory is not evidence that receive owns it. A published
   directory no longer has the marker that licenses resume and cleanup. *)
Definition admits_staging_reuse (directory owned : bool) := andb directory owned.

Theorem unowned_staging_is_never_reused directory :
  admits_staging_reuse directory false = false.
Proof. destruct directory; reflexivity. Qed.

Print Assumptions unowned_staging_is_never_reused.
