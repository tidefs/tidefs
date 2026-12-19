(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith.PeanoNat.
Import ListNotations.

(* Discovery supplies the distinct reachable UUIDs of the requested name.
   A hold request, including an inspection, carries the resolved UUID. *)
Inductive HoldOperation := Hold | Release | InspectHolds.

Definition hold_request {Uuid : Type} (op : HoldOperation) (owners : list Uuid)
    : option (Uuid * HoldOperation) :=
  match owners with
  | [owner] => Some (owner, op)
  | _ => None
  end.

Theorem snapshot_hold_requires_unique_owner {Uuid : Type} (owners : list Uuid) op owner :
  hold_request op owners = Some (owner, op) -> owners = [owner].
Proof. destruct owners as [|first [|second rest]]; cbn; congruence. Qed.

Theorem ambiguous_snapshot_hold_never_sends {Uuid : Type} (first second : Uuid) rest op :
  hold_request op (first :: second :: rest) = None.
Proof. reflexivity. Qed.

(* A qualified request may act only if the mounted engine still has the
   catalog identity resolved for its source. There is no primary fallback. *)
Definition qualified_hold_request (op : HoldOperation) (source : option nat) (mounted : nat) :=
  match source with
  | Some requested => if Nat.eqb requested mounted then Some (mounted, op) else None
  | None => None
  end.

Theorem qualified_hold_requires_exact_mount op source mounted :
  qualified_hold_request op source mounted = Some (mounted, op) -> source = Some mounted.
Proof.
  destruct source as [requested|]; cbn; [|discriminate].
  destruct (Nat.eqb requested mounted) eqn:equal; [|discriminate].
  apply Nat.eqb_eq in equal. now subst requested.
Qed.

Print Assumptions qualified_hold_requires_exact_mount.

(* Explicit members select a UUID independently of name discovery. The live
   lookup is for that UUID only; it cannot substitute a same-name Pool. *)
Definition explicit_hold_request {Uuid : Type}
    (op : HoldOperation) (admitted : option Uuid) (reachable : Uuid -> bool) :=
  match admitted with
  | Some uuid => if reachable uuid then Some (uuid, op) else None
  | None => None
  end.

Theorem explicit_hold_routes_only_to_admitted_uuid {Uuid : Type}
    op admitted reachable (uuid : Uuid) :
  explicit_hold_request op admitted reachable = Some (uuid, op) ->
  admitted = Some uuid /\ reachable uuid = true.
Proof.
  destruct admitted as [selected|]; cbn; [|discriminate].
  destruct (reachable selected) eqn:live; [|discriminate].
  intro routed. inversion routed; subst. split; [reflexivity|exact live].
Qed.

Theorem explicit_hold_refuses_an_unreachable_uuid {Uuid : Type}
    op reachable (uuid : Uuid) :
  reachable uuid = false -> explicit_hold_request op (Some uuid) reachable = None.
Proof. cbn. now intros ->. Qed.

Print Assumptions explicit_hold_routes_only_to_admitted_uuid.
Print Assumptions explicit_hold_refuses_an_unreachable_uuid.

(* Admission checks the requested rows only. A refusal yields no prefix of
   the report, even when earlier rows passed. *)
Definition live_hold_report {Row : Type} (verified : Row -> bool) (rows : list Row) :=
  if forallb verified rows then Some rows else None.

Theorem live_hold_report_requires_verified_rows {Row : Type}
    (verified : Row -> bool) (rows : list Row) row :
  live_hold_report verified rows = Some rows -> In row rows -> verified row = true.
Proof.
  unfold live_hold_report. destruct (forallb verified rows) eqn:ok; [|discriminate].
  intros _ member. now apply forallb_forall with (x := row) in ok.
Qed.

Print Assumptions live_hold_report_requires_verified_rows.

(* An unfiltered report includes positive counts from visible secondary
   mounts. A named lookup is not subject to the positive-count filter. *)
Definition secondary_hold_counts (visible : bool) (counts : list nat) :=
  if visible then filter (fun count => 0 <? count) counts else nil.

Theorem secondary_hold_requires_visible_mount_and_positive_count visible counts count :
  In count (secondary_hold_counts visible counts) -> visible = true /\ 0 < count.
Proof.
  destruct visible; cbn; [|contradiction].
  intro listed. apply filter_In in listed as [_ positive].
  split; [reflexivity|now apply Nat.ltb_lt].
Qed.

Print Assumptions secondary_hold_requires_visible_mount_and_positive_count.

(* This is admission, before the existing synchronous publication. A failed
   root check must not start a hold-count update. *)
Definition live_hold_after_admission (verified : bool) (count : nat) :=
  if verified then S count else count.

Theorem live_hold_does_not_increment_unverified_root verified count :
  live_hold_after_admission verified count = S count -> verified = true.
Proof.
  destruct verified; cbn; [reflexivity|].
  induction count; [discriminate|].
  intro impossible. apply IHcount. now injection impossible.
Qed.

Print Assumptions live_hold_does_not_increment_unverified_root.

Definition live_release_after_admission (verified : bool) (count : nat) :=
  if verified then Nat.pred count else count.

Theorem live_release_preserves_hold_on_unverified_root count :
  live_release_after_admission false count = count.
Proof. reflexivity. Qed.

Theorem live_release_requires_verified_root_to_decrement verified count :
  live_release_after_admission verified (S count) = count -> verified = true.
Proof.
  destruct verified; cbn; [reflexivity|].
  induction count; [discriminate|].
  intro impossible. apply IHcount. now injection impossible.
Qed.

Print Assumptions live_release_preserves_hold_on_unverified_root.
Print Assumptions live_release_requires_verified_root_to_decrement.

(* Exact mount routing happens first. On that mount, the mutation guard
   must refuse edits without turning a read-only mount into an unsupported
   command. Inspection follows its existing retained-root check. *)
Inductive HoldMutationGuard := WritableMount | ReadOnlyMount | FencedMount.
Inductive HoldAdmission := InspectRetainedRoot | EditRetainedRoot | RefuseReadOnly | RefuseFenced.

Definition admit_mounted_hold operation guard :=
  match operation, guard with
  | InspectHolds, _ => InspectRetainedRoot
  | _, WritableMount => EditRetainedRoot
  | _, ReadOnlyMount => RefuseReadOnly
  | _, FencedMount => RefuseFenced
  end.

Theorem readonly_hold_cannot_edit_or_prevent_inspection :
  admit_mounted_hold Hold ReadOnlyMount = RefuseReadOnly /\
  admit_mounted_hold Release ReadOnlyMount = RefuseReadOnly /\
  admit_mounted_hold InspectHolds ReadOnlyMount = InspectRetainedRoot.
Proof. repeat split. Qed.

Theorem hold_edit_requires_writable_mount operation guard :
  admit_mounted_hold operation guard = EditRetainedRoot -> guard = WritableMount.
Proof. destruct operation, guard; cbn; congruence. Qed.

Print Assumptions readonly_hold_cannot_edit_or_prevent_inspection.
Print Assumptions hold_edit_requires_writable_mount.
