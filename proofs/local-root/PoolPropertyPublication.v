(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Init.Logic.

(* One Pool owner changes a complete property set. A known refusal has not
   started publication; an uncertain result may select either root on reopen.
   The model assumes those publisher classifications and does not model disk
   encoding, I/O, or the append planner's accounting. *)
Section Publication.
Context {Properties : Type}.

Inductive owner :=
| Writable (selected : Properties)
| ReopenRequired (last_confirmed proposed : Properties).

Inductive publication := Refused | Published | Uncertain.

Definition set_properties state candidate result :=
  match state with
  | Writable previous =>
      match result with
      | Refused => Writable previous
      | Published => Writable candidate
      | Uncertain => ReopenRequired previous candidate
      end
  | ReopenRequired _ _ => state
  end.

Definition live_properties state :=
  match state with Writable p | ReopenRequired p _ => p end.

(* An unrelated writer consumes only the selected property set. *)
Definition carry_properties state :=
  match state with Writable p => Some p | ReopenRequired _ _ => None end.

Definition can_recover state recovered :=
  match state with
  | Writable p => recovered = p
  | ReopenRequired previous candidate => recovered = previous \/ recovered = candidate
  end.

Theorem refusal_does_not_expose_or_carry_candidate previous candidate :
  let after := set_properties (Writable previous) candidate Refused in
  live_properties after = previous /\ carry_properties after = Some previous /\
  (forall recovered, can_recover after recovered -> recovered = previous).
Proof. simpl. auto. Qed.

Theorem success_installs_the_properties_for_later_writers previous candidate :
  let after := set_properties (Writable previous) candidate Published in
  live_properties after = candidate /\ carry_properties after = Some candidate.
Proof. simpl. auto. Qed.

Theorem uncertain_is_fenced_until_recovery previous candidate other result :
  let after := set_properties (Writable previous) candidate Uncertain in
  live_properties after = previous /\ carry_properties after = None /\
  set_properties after other result = after /\
  (forall recovered, can_recover after recovered <-> recovered = previous \/ recovered = candidate).
Proof. simpl. repeat split; auto. Qed.
End Publication.

Print Assumptions refusal_does_not_expose_or_carry_candidate.
Print Assumptions success_installs_the_properties_for_later_writers.
Print Assumptions uncertain_is_fenced_until_recovery.

(* Writable open can itself recover or bootstrap a Pool. An assignment
   rejected by checks that do not depend on Pool state must not reach it. *)
Definition admit_open {Media : Type} (valid : bool) (open_write : Media -> Media)
    (before : Media) : bool * Media :=
  if valid then (true, open_write before) else (false, before).

Theorem rejected_assignment_never_opens_writable {Media : Type}
    (open_write : Media -> Media) before :
  admit_open false open_write before = (false, before).
Proof. reflexivity. Qed.

Print Assumptions rejected_assignment_never_opens_writable.

(* An offline update can enter writable recovery only while holding the
   exact claim and the roster admitted under it. A known refusal can release
   the claim without activating the Pool. *)
Definition offline_open {Media : Type} (valid claim roster : bool)
    (open_write : Media -> Media) (before : Media) : bool * Media :=
  admit_open (if valid then if claim then roster else false else false) open_write before.

Theorem unowned_offline_assignment_preserves_media {Media : Type}
    valid roster (open_write : Media -> Media) before :
  offline_open valid false roster open_write before = (false, before).
Proof. destruct valid; reflexivity. Qed.

Theorem offline_assignment_opens_only_under_exact_custody {Media : Type}
    valid claim roster (open_write : Media -> Media) before :
  fst (offline_open valid claim roster open_write before) = true ->
  valid = true /\ claim = true /\ roster = true.
Proof. destruct valid, claim, roster; cbn; intuition discriminate. Qed.

Print Assumptions unowned_offline_assignment_preserves_media.
Print Assumptions offline_assignment_opens_only_under_exact_custody.

(* An authenticated existing filesystem can prove the selected local entry
   unchanged. A missing filesystem does not authorize skipping bootstrap. *)
Definition may_skip_publication (authenticated_existing same_local_entry : bool) : bool :=
  authenticated_existing && same_local_entry.

Theorem unchanged_authenticated_entry_preserves_media {Media : Type}
    (open_write : Media -> Media) before :
  let skip := may_skip_publication true true in
  admit_open (if skip then false else true) open_write before = (false, before).
Proof. reflexivity. Qed.

Theorem no_existing_filesystem_never_skips same_local_entry :
  may_skip_publication false same_local_entry = false.
Proof. reflexivity. Qed.

Print Assumptions unchanged_authenticated_entry_preserves_media.
Print Assumptions no_existing_filesystem_never_skips.

(* Failed claim cleanup does not erase an unchanged finding or authorize
   a success receipt. This path does not open a writer. *)
Definition finish_unchanged_assignment {Media : Type} (before : Media) (released : bool) :=
  (before, true, released).

Theorem failed_release_preserves_unchanged_assignment {Media : Type} (before : Media) :
  finish_unchanged_assignment before false = (before, true, false).
Proof. reflexivity. Qed.

Print Assumptions failed_release_preserves_unchanged_assignment.

(* The block-only case is selected from the admitted catalog. Raw filesystem
   evidence cannot authorize a report, and a filesystem is never exempt from
   authentication merely because the same Pool also contains volumes. *)
Inductive PropertySource := BlockOnly | ContainsFilesystem | NoDataset.
Definition may_inspect (source : PropertySource) (raw_slots filesystem_authenticated : bool) : bool :=
  match source with
  | BlockOnly => if raw_slots then false else true
  | ContainsFilesystem => filesystem_authenticated
  | NoDataset => false
  end.

Theorem block_only_properties_have_no_filesystem_bypass source raw_slots :
  may_inspect source raw_slots false = true -> source = BlockOnly /\ raw_slots = false.
Proof. destruct source, raw_slots; cbn; intuition discriminate. Qed.

Print Assumptions block_only_properties_have_no_filesystem_bypass.
