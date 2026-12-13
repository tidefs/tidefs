(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.
Require NativeMoveReadback.
Import ListNotations.
Module R := NativeMoveReadback.

(* Same-member, same-epoch, nonrotating ordinary append only. The index
   value stands for an exact immutable record (identity, placement, digest
   and bytes), not a key or a checksum. The cold loader must actually
   authenticate the requested record and receipt. 'same interpretation'
   below assumes record bodies untouched below the append and compatible
   decode authority (including the monotone reservation floor); it does not assert that media has no latent damage. *)
Definition records := nat -> option nat.
Definition overlay (before staged : records) : records := fun k =>
  match staged k with Some row => Some row | None => before k end.
Definition new_objects_only (authority : list nat) (before staged : records) :=
  forall k row, staged k = Some row -> In k authority \/ before k = None.
Definition present (before : records) k := exists row, before k = Some row.

Record keys := Keys { payload_key : nat; receipt_key : nat }.
Definition pair (index : records) (k : keys) :=
  (index (payload_key k), index (receipt_key k)).
Definition protected_pair authority before k :=
  ~ In (payload_key k) authority /\ ~ In (receipt_key k) authority /\
  present before (payload_key k) /\ present before (receipt_key k).

Lemma nonauthority_live_row_unchanged authority before staged k :
  new_objects_only authority before staged ->
  ~ In k authority -> present before k -> overlay before staged k = before k.
Proof.
  intros Fresh Separate [row Live]. unfold overlay.
  destruct (staged k) as [new|] eqn:Stage; [|reflexivity].
  destruct (Fresh k new Stage) as [Member|Vacant]; [contradiction|congruence].
Qed.

Theorem carried_payload_and_receipt_unchanged authority before staged k :
  new_objects_only authority before staged -> protected_pair authority before k ->
  pair (overlay before staged) k = pair before k.
Proof.
  intros Fresh [P [R [PL RL]]]. unfold pair; f_equal;
    eauto using nonauthority_live_row_unchanged.
Qed.

Section RetainedSubtree.
Variable identity_keys : R.binding -> keys.
Variable decode : R.binding -> (option nat * option nat) -> option R.page.
Definition load (idx : records) (ref : R.binding) := decode ref (pair idx (identity_keys ref)).

(* Cold admission proves the subtree and accounts for both keys of every
   node. Production need not keep or enumerate this derivation per edit:
   derive it by traversing the old admitted tree once, then update the
   checked summary only along changed paths. Global no-shadow is enforced
   by tests on the staged keys alone, not by walking the kept subtree. *)
Inductive retained (authority : list nat) (idx : records) : R.binding -> list nat -> Prop :=
| RetainedLeaf r row : protected_pair authority idx (identity_keys r) ->
    load idx r = Some (R.Leaf row) -> retained authority idx r [row]
| RetainedBranch r l t xs ys : protected_pair authority idx (identity_keys r) ->
    load idx r = Some (R.Branch l t) ->
    retained authority idx l xs -> retained authority idx t ys ->
    retained authority idx r (xs ++ ys).

Theorem retained_subtree_survives_fresh_append authority before staged r rows :
  new_objects_only authority before staged ->
  retained authority before r rows -> R.cold (load (overlay before staged)) r rows.
Proof.
  intros Fresh Retained. induction Retained as [r row P Load|r l t xs ys P Load L IHL T IHT].
  - apply R.ColdLeaf. unfold load in *. now rewrite (carried_payload_and_receipt_unchanged _ _ _ _ Fresh P).
  - eapply R.ColdBranch; [|exact IHL|exact IHT]. unfold load in *.
    now rewrite (carried_payload_and_receipt_unchanged _ _ _ _ Fresh P).
Qed.

(* Combine with exact changed-page reads. 'confirmed' determines want and
   observed from the raw transition. It must not be manufactured by the
   planner. An append which rotates, moves records, or rewrites an existing
   payload/receipt is not covered by this theorem. *)
Theorem checked_cut_agrees_after_fresh_append authority before staged keep cache
    readback credit want observed plan got :
  new_objects_only authority before staged ->
  (forall ref, keep ref = true -> retained authority before ref (cache ref)) ->
  (forall ref, In ref (R.changed_refs (R.root want) plan) ->
    readback ref = load (overlay before staged) ref) ->
  R.installed keep readback credit want observed plan = Some got ->
  R.cold (load (overlay before staged)) (R.root got) (R.promised_rows cache plan).
Proof.
  intros Fresh Old Reads Installed.
  assert (Preserved : forall ref, keep ref = true ->
      R.cold (load (overlay before staged)) ref (cache ref)).
  { intros ref K. eapply retained_subtree_survives_fresh_append; eauto. }
  exact (proj2 (proj2 (proj2 (R.installed_needs_exact_readback
    keep cache (load (overlay before staged)) Preserved
    readback credit want observed plan got Reads Installed)))).
Qed.
End RetainedSubtree.

(* These examples show why vacancy checks include receipt keys and why
   being present under a replaceable authority key cannot justify a
   retained certificate. *)
Definition before k := if k =? 2 then Some 17 else if k =? 3 then Some 19 else None.
Definition receipt_only k := if k =? 3 then Some 20 else None.
Example changing_only_the_receipt_changes_the_pair :
  overlay before receipt_only 2 = before 2 /\
  pair (overlay before receipt_only) (Keys 2 3) <> pair before (Keys 2 3).
Proof. split; [reflexivity|discriminate]. Qed.
Example authority_key_cannot_supply_a_kept_receipt :
  ~ protected_pair [3] before (Keys 2 3).
Proof. intros [_ [NotAuthority _]]. apply NotAuthority. now left. Qed.
