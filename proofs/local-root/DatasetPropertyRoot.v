(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Arith Bool List.

(* Project the selected Pool composition onto its dataset references and
   catalog. Dirty filesystem state is not an input. An uncertain attempt
   fences the owner; recovery, not this transition, decides old or new. *)
Section Publication.
Context {Roots Catalog : Type}.
Inductive Outcome := Refused | Uncertain | Durable.
Definition select (old : Roots * Catalog) (staged : Catalog) (result : Outcome)
    : (Roots * Catalog) * bool :=
  match result with
  | Refused => (old, false)
  | Uncertain => (old, true)
  | Durable => ((fst old, staged), false)
  end.

Theorem same_selected_roots old staged result :
  fst (fst (select old staged result)) = fst old.
Proof. destruct result; reflexivity. Qed.

Theorem selects_catalog_only_on_success old staged :
  fst (select old staged Refused) = old /\
  fst (select old staged Uncertain) = old /\
  fst (select old staged Durable) = (fst old, staged).
Proof. repeat split; reflexivity. Qed.

Theorem uncertain_needs_reopen old staged :
  snd (select old staged Uncertain) = true.
Proof. reflexivity. Qed.
End Publication.

Print Assumptions same_selected_roots.
Print Assumptions selects_catalog_only_on_success.
Print Assumptions uncertain_needs_reopen.

Module Pending.
Import ListNotations.

(* After a clean refusal with no prior staged edit, the selected catalog
   is unchanged. Could a private candidate still be present? Project each
   successful observation onto the committed catalog; None is a blocked
   dirty FLUSH. Count only a file checkpoint which actually consumes the
   candidate. All other admission conditions are held fixed and satisfied. *)
Inductive event := Inspect | FileCheckpoint | VolumeFlush.

Section Probe.
Context {Catalog : Type}.
Fixpoint observe (committed : Catalog) (pending : option Catalog)
    (events : list event) : list (option Catalog) :=
  match events with
  | [] => []
  | Inspect :: rest => Some committed :: observe committed pending rest
  | FileCheckpoint :: rest =>
      let next := match pending with None => committed | Some c => c end in
      Some next :: observe next None rest
  | VolumeFlush :: rest =>
      (match pending with None => Some committed | Some _ => None end)
        :: observe committed pending rest
  end.

Fixpoint probes_pending (events : list event) : bool :=
  match events with
  | Inspect :: rest => probes_pending rest
  | VolumeFlush :: _ => true
  | _ => false
  end.

(* Necessary even if the only possible leak was a byte-identical copy.
   Sufficient against *any* candidate, not just one changing a field. *)
Theorem probe_exact (old : Catalog) events :
  (forall p, observe old p events = observe old None events -> p = None)
  <-> probes_pending events = true.
Proof.
  split.
  - intro detect. destruct (probes_pending events) eqn:E; [reflexivity|].
    exfalso. assert (same : observe old (Some old) events = observe old None events).
    { clear detect. induction events as [|[| |] rest IH]; simpl in *;
        try reflexivity; [now rewrite IH | discriminate]. }
    discriminate (detect _ same).
  - intros E [p|] same; [|reflexivity].
    induction events as [|[| |] rest IH]; simpl in *; try discriminate.
    apply IH; [exact E|now inversion same].
Qed.
End Probe.
Print Assumptions probe_exact.
End Pending.

Module Edit.
(* A public edit checks the selected row even for a clear or a no-op.
   A caller with a staged transaction retains it; the edit never borrows
   that slot. Clean denotes omission in the original property bytes. *)
Section Admission.
Context {Row : Type} (clean : Row -> bool).

Definition admit (pending : option Row) (ordinary : bool) (old new : Row) :=
  match pending with
  | Some _ => false
  | None => clean old && ordinary && clean new
  end.

Theorem admit_exact pending ordinary old new :
  admit pending ordinary old new = true <->
  pending = None /\ clean old = true /\ ordinary = true /\ clean new = true.
Proof.
  destruct pending; simpl; [split; [discriminate|intros [H _]; discriminate]|].
  rewrite !andb_true_iff. tauto.
Qed.

(* For a low-level transaction, join each surviving or new row to the
   selected catalog by stable ID. A clean sibling may change beside an
   unchanged row that predates the create check, even across a rename. *)
Variable same : Row -> Row -> bool.
Hypothesis same_exact : forall x y, same x y = true <-> x = y.

Definition safe (previous : option Row) (next : Row) :=
  match previous with
  | None => clean next
  | Some old => same old next || (clean old && clean next)
  end.

Theorem unchanged_or_clean previous next :
  safe previous next = true <->
  previous = Some next \/
  (clean next = true /\ forall old, previous = Some old -> clean old = true).
Proof.
  destruct previous as [old|]; simpl.
  - rewrite orb_true_iff, andb_true_iff, same_exact. split.
    + intros [->|[H K]]; [now left|right; split; [exact K|]].
      intros x E. now injection E as <-.
    + intros [E|[K H]]; [left; now injection E|right; split; [now apply H|exact K]].
  - split; [intro H; right; split; [exact H|intros; discriminate]|].
    intros [E|[H _]]; [discriminate|exact H].
Qed.
End Admission.
Print Assumptions admit_exact.
Print Assumptions unchanged_or_clean.
End Edit.

Module ExportedVolumeEdit.
(* Inspection returns a change only for a valid, non-no-op request. The
   witness pairs the exact typed volume with its validated replacement row.
   Replanning under the same claim may reject but may not widen either. *)
Definition exact (admitted : nat * nat) (planned : option (nat * nat)) :=
  match planned with
  | Some (volume, row) => Nat.eqb (fst admitted) volume && Nat.eqb (snd admitted) row
  | None => false
  end.

Definition may_retire claimed overflow admitted before :=
  claimed && overflow && exact admitted before.

Definition may_select claimed overflow admitted before after retired :=
  claimed && exact admitted before && exact admitted after && (negb overflow || retired).

Theorem no_change_never_retires claimed overflow admitted :
  may_retire claimed overflow admitted None = false.
Proof. unfold may_retire; now rewrite andb_false_r. Qed.

Theorem failed_retirement_never_selects claimed admitted before after :
  may_select claimed true admitted before after false = false.
Proof. unfold may_select; now rewrite andb_false_r. Qed.

Theorem selection_requires_exact_plans claimed overflow admitted before after retired :
  may_select claimed overflow admitted before after retired = true ->
  before = Some admitted /\ after = Some admitted.
Proof.
  unfold may_select, exact. destruct admitted as [a b].
  destruct before as [[c d]|], after as [[e f]|]; simpl;
    try (intros H; repeat rewrite andb_false_r in H; discriminate).
  rewrite !andb_true_iff, !Nat.eqb_eq.
  intros [[[Claim [A B]] [C D]] Settled]. now subst.
Qed.
Print Assumptions no_change_never_retires.
Print Assumptions failed_retirement_never_selects.
Print Assumptions selection_requires_exact_plans.
End ExportedVolumeEdit.
