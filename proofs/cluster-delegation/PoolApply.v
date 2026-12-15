(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require Import List PeanoNat Bool.
Import ListNotations.

(* Projection of successful, first-time writes from the retained committed
   log. Authority, refused operations and receipt deduplication are checked
   by the log machine; an apply stamp identifies the exact committed entry.
   Identities abstract authenticated bytes (no digest collisions). The Pool
   selects a root and a chain head in one crash-atomic publication. *)
Record stamp := Stamp {
  index : nat; term : nat; entry_digest : nat;
  before_root : nat; after_root : nat
}.
Definition stamp_eq s t :=
  (index s =? index t) && (term s =? term t) &&
  (entry_digest s =? entry_digest t) &&
  (before_root s =? before_root t) && (after_root s =? after_root t).
Lemma stamp_eq_exact s t : stamp_eq s t = true <-> s = t.
Proof.
  unfold stamp_eq. repeat rewrite andb_true_iff. repeat rewrite Nat.eqb_eq.
  destruct s, t; simpl. split.
  - intros [[[[? ?] ?] ?] ?]; subst; reflexivity.
  - intro E; inversion E; auto.
Qed.

Fixpoint root_of (base : nat) (xs : list stamp) :=
  match xs with [] => base | x::rest => root_of (after_root x) rest end.
Fixpoint consume (stored committed : list stamp) : option (list stamp) :=
  match stored, committed with
  | [], _ => Some committed
  | x::xs, y::ys => if stamp_eq x y then consume xs ys else None
  | _, [] => None
  end.
Definition recover base selected stored committed :=
  if selected =? root_of base stored then consume stored committed else None.

Lemma consumed_exact_prefix stored committed suffix :
  consume stored committed = Some suffix <-> committed = stored ++ suffix.
Proof.
  revert committed; induction stored as [|s ss IH]; intros [|c cs]; simpl.
  - split; congruence.
  - split; congruence.
  - split; discriminate.
  - destruct (stamp_eq s c) eqn:E.
    + apply stamp_eq_exact in E; subst c; rewrite IH; split; congruence.
    + split; [discriminate|]. intro H; injection H as H _. subst c.
      assert (stamp_eq s s = true) by (apply stamp_eq_exact; reflexivity).
      congruence.
Qed.
Theorem replay_suffix_only base selected stored committed suffix :
  recover base selected stored committed = Some suffix <->
  selected = root_of base stored /\ committed = stored ++ suffix.
Proof.
  unfold recover. destruct (Nat.eqb_spec selected (root_of base stored));
    [rewrite consumed_exact_prefix; tauto|split; [discriminate|tauto]].
Qed.
Lemma root_append base xs ys : root_of base (xs ++ ys) = root_of (root_of base xs) ys.
Proof. revert base; induction xs; simpl; auto. Qed.
Theorem recovered_root_matches_full_replay base selected stored committed suffix :
  recover base selected stored committed = Some suffix ->
  root_of selected suffix = root_of base committed.
Proof. rewrite replay_suffix_only. intros [-> ->]. symmetry. apply root_append. Qed.

(* An uncertain publication may select the old pair or the new pair. Both
   cuts replay to the same committed root, but only the old cut writes again. *)
Theorem publication_cut base xs x tail (visible : bool) :
  let committed := xs ++ x::tail in
  let stored := if visible then xs ++ [x] else xs in
  recover base (root_of base stored) stored committed =
    Some (if visible then tail else x::tail).
Proof.
  apply replay_suffix_only. split; [reflexivity|]. destruct visible;
    [now rewrite <- app_assoc|reflexivity].
Qed.

(* Preparing the graph, typed root and receipt can leave unreachable bytes
   on media. Only selection makes the next receipt part of history. *)
Definition batch_history (stored : list stamp) (write : stamp)
    (sealed selected : bool) :=
  if sealed && selected then stored ++ [write] else stored.

Theorem unsealed_volume_batch_replays_write base stored write tail selected :
  recover base (root_of base stored) (batch_history stored write false selected)
    (stored ++ write :: tail) = Some (write :: tail).
Proof. apply replay_suffix_only. auto. Qed.

Theorem sealed_volume_batch_replays_only_unselected_suffix base stored write tail selected :
  let visible := batch_history stored write true selected in
  recover base (root_of base visible) visible (stored ++ write :: tail) =
    Some (if selected then tail else write :: tail).
Proof. unfold batch_history. apply publication_cut. Qed.

Print Assumptions unsealed_volume_batch_replays_write.
Print Assumptions sealed_volume_batch_replays_only_unselected_suffix.

(* Bootstrap inspection reports the authenticated, selected volume in an
   offline unbound Pool. The report is not a voter, binding or grant. Pool
   import supplies topology and custody; closure verification supplies the
   validity of the selected volume and every reachable record. *)
Record seed := Seed { pool_id : nat; dataset_id : nat; digest : nat; capacity : nat }.
Definition inspect_seed (selected : seed) (complete bound verified : bool) : option seed :=
  if complete && negb bound && verified then Some selected else None.

Theorem seed_report_exact selected complete bound verified reported :
  inspect_seed selected complete bound verified = Some reported <->
  complete = true /\ bound = false /\ verified = true /\ selected = reported.
Proof.
  unfold inspect_seed. split.
  - destruct complete, bound, verified; simpl; intro H; try discriminate H.
    inversion H. repeat split.
  - intros [-> [-> [-> ->]]]. reflexivity.
Qed.
