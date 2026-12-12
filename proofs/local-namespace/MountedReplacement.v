(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Bool.Bool.
Require Import Rename.

(* One plain rename of distinct regular files, within one parent. [base]
   denotes the exact dataset incarnation and namespace/content dependency
   cut, not merely a generation or a name. The Pool validates that token
   and verifies the stable record; this model does not implement either. *)
Record replacement := ReplaceAt {
  base : nat; from_name : nat; to_name : nat; moved : nat; displaced : nat;
  displaced_links : nat
}.
Definition binding_is (name : nat -> option nat) key id :=
  match name key with Some found => found =? id | None => false end.
Definition matches current name r :=
  (current =? base r) && negb (from_name r =? to_name r) &&
  negb (moved r =? displaced r) && (0 <? displaced_links r) &&
  binding_is name (from_name r) (moved r) &&
  binding_is name (to_name r) (displaced r).

Inductive retention := Linked (remaining : nat) | Orphan | Retired.
Definition displace n (held : bool) :=
  match n with S (S links) => Linked (S links)
  | _ => if held then Orphan else Retired end.

Record view := View {
  names : nat -> option nat;
  target : retention
}.
Definition redo current names held r :=
  if matches current names r then
    Some (View (stage Nat.eq_dec Move names (from_name r) (to_name r))
               (displace (displaced_links r) held))
  else None.

Lemma binding_is_exact name k i : binding_is name k i = true <-> name k = Some i.
Proof. unfold binding_is; destruct (name k); rewrite ?Nat.eqb_eq; intuition congruence. Qed.

Theorem matches_exact current name r : matches current name r = true <->
  current = base r /\ from_name r <> to_name r /\ moved r <> displaced r /\
  0 < displaced_links r /\ name (from_name r) = Some (moved r) /\
  name (to_name r) = Some (displaced r).
Proof.
  unfold matches; rewrite !andb_true_iff, !negb_true_iff, !Nat.eqb_eq,
  !Nat.eqb_neq, Nat.ltb_lt, !binding_is_exact; tauto.
Qed.

Theorem redo_exact current name h r v : redo current name h r = Some v ->
  current = base r /\ names v (from_name r) = None /\
  names v (to_name r) = Some (moved r) /\
  target v = displace (displaced_links r) h /\
  forall k, k <> from_name r -> k <> to_name r -> names v k = name k.
Proof.
  unfold redo; destruct (matches current name r) eqn:E; [|discriminate].
  intro R; inversion R; subst v; cbn [names target].
  apply matches_exact in E as (B & N & I & _ & S & D).
  assert (plan Replace (classify Nat.eq_dec (moved r) (name (to_name r))) = Move) as P.
  { apply (proj1 (plan_exact Nat.eq_dec _ _ _ _)); rewrite D; now constructor. }
  pose proof (move_observations Nat.eq_dec Nat.eq_dec _ _ _ _ _ S P) as (A & Z & K).
  tauto.
Qed.

Theorem stale_base_refused current name h r : current <> base r ->
  redo current name h r = None.
Proof.
  intro N; unfold redo; destruct (matches current name r) eqn:E; [|reflexivity].
  apply matches_exact in E; tauto.
Qed.

Theorem redo_cannot_apply_twice current name h r v current' h' :
  redo current name h r = Some v -> redo current' (names v) h' r = None.
Proof.
  intro A; pose proof (redo_exact _ _ _ _ _ A) as (_ & Old & _).
  unfold redo; destruct (matches current' (names v) r) eqn:E; [|reflexivity].
  apply matches_exact in E as (_ & _ & _ & _ & Wrong & _); congruence.
Qed.

Theorem another_link_keeps_inode n h : displace (S (S n)) h = Linked (S n).
Proof. reflexivity. Qed.
Theorem last_link_open_is_orphan : displace 1 true = Orphan.
Proof. reflexivity. Qed.
Theorem last_link_closed_is_retired : displace 1 false = Retired.
Proof. reflexivity. Qed.

(* The cold scanner supplies this classification only after checking exact
   coverage of this same operation on the selected root. A stable head over
   damaged or mismatched dependencies must refuse rather than expose the old
   namespace. Prepared data beyond the head does not take effect. On a new
   boot there are no old FUSE handles. Persistent links are not handles. *)
Inductive position := Prepared | Uncovered | Covered | Unverifiable.
Definition restart phase current (old : view) r :=
  match phase with
  | Prepared | Covered => Some old
  | Uncovered => redo current (names old) false r
  | Unverifiable => None
  end.

Theorem uncovered_ack_recovers_named_result current old r live h :
  redo current (names old) h r = Some live ->
  exists cold, restart Uncovered current old r = Some cold /\
    names cold = names live /\ target cold = displace (displaced_links r) false.
Proof.
  unfold redo; destruct (matches current (names old) r) eqn:E; [|discriminate].
  intro R; inversion R; subst live; unfold restart, redo. rewrite E.
  eexists; repeat split.
Qed.

Theorem covered_does_not_repeat current root r : restart Covered current root r = Some root.
Proof. reflexivity. Qed.
Theorem prepared_ignores_tail current root r : restart Prepared current root r = Some root.
Proof. reflexivity. Qed.
Theorem uncertain_head_refuses current root r : restart Unverifiable current root r = None.
Proof. reflexivity. Qed.

(* Unlinking the inode is not permission to reuse its data or reservations.
   Pool reclamation is separate: an older selectable root, snapshot, link
   or handle can still protect the displaced graph. *)
Definition may_reclaim in_root in_snapshot held linked :=
  negb (in_root || in_snapshot || held || linked).
Theorem reclaim_requires_no_reference a b c d : may_reclaim a b c d = true <->
  a = false /\ b = false /\ c = false /\ d = false.
Proof. unfold may_reclaim; destruct a,b,c,d; simpl; intuition discriminate. Qed.
