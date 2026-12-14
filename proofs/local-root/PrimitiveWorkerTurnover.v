(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool Lia.

(* One optional worker slot in a serialized node ledger. Other charges
   exclude this slot. The Pool owns demand, not the node's worker grant. *)
Record policy := Policy {
  pool_limit : nat;
  node_limit : nat;
  base_reserved : nat
}.

Record observation := Observation {
  pool_incarnation : nat;
  policy_revision : nat;
  wants_worker : bool
}.

Record grant := Grant { node_incarnation : nat; worker_slot : nat; generation : nat }.
Definition same_grant a b :=
  (node_incarnation a =? node_incarnation b) && (worker_slot a =? worker_slot b) &&
  (generation a =? generation b).

Inductive slot := Vacant (next : nat) | Starting (g : grant) | Running (g : grant)
                | Retiring (g : grant).
Definition charged s := match s with Vacant _ => 0 | _ => 1 end.

Definition start cfg current_owner revision node_epoch slot_id pool_others node_others observed s :=
  match s with
  | Vacant next =>
      if wants_worker observed && (pool_incarnation observed =? current_owner) &&
         (policy_revision observed =? revision) && (S pool_others <=? pool_limit cfg) &&
         (base_reserved cfg + S node_others <=? node_limit cfg)
      then Starting (Grant node_epoch slot_id next) else s
  | _ => s
  end.

Definition started s reported :=
  match s with
  | Starting g => if same_grant g reported then Running g else s
  | _ => s
  end.

Definition retire s :=
  match s with Starting g | Running g => Retiring g | _ => s end.

(* Terminal includes a failed spawn proven never to have started a thread.
   A stop request or stale notification is not a join. *)
Definition settle s reported terminal :=
  match s with
  | Retiring g =>
      if same_grant g reported && terminal then Vacant (S (generation g)) else s
  | _ => s
  end.

Lemma same_grant_exact a b : same_grant a b = true <-> a = b.
Proof.
  destruct a, b; unfold same_grant; simpl.
  rewrite !andb_true_iff, !Nat.eqb_eq. split; [intros [[? ?] ?]; subst; reflexivity|].
  intros E; inversion E; auto.
Qed.

Theorem start_requires_current_demand_and_both_limits cfg owner rev epoch id p n obs next g :
  start cfg owner rev epoch id p n obs (Vacant next) = Starting g ->
  wants_worker obs = true /\ pool_incarnation obs = owner /\ policy_revision obs = rev /\
  p + charged (Starting g) <= pool_limit cfg /\
  base_reserved cfg + n + charged (Starting g) <= node_limit cfg /\ g = Grant epoch id next.
Proof.
  unfold start. destruct (_ && _ && _ && _ && _) eqn:E; [|discriminate].
  intros [= <-]. rewrite !andb_true_iff, !Nat.eqb_eq, !Nat.leb_le in E.
  simpl. intuition lia.
Qed.

Theorem a_spawn_or_retirement_keeps_its_charge s reported :
  charged (started s reported) = charged s /\ charged (retire s) = charged s.
Proof.
  destruct s; simpl; try (split; reflexivity).
  destruct (same_grant g reported); split; reflexivity.
Qed.

Theorem a_late_start_report_cannot_resume_a_retiring_worker g reported :
  started (retire (Starting g)) reported = Retiring g.
Proof. reflexivity. Qed.

Theorem an_unjoined_worker_is_not_reusable s reported : settle s reported false = s.
Proof. destruct s; simpl; try reflexivity. now rewrite andb_false_r. Qed.

Theorem return_requires_the_exact_retiring_grant g reported terminal next :
  settle (Retiring g) reported terminal = Vacant next ->
  reported = g /\ terminal = true /\ next = S (generation g).
Proof.
  simpl. destruct (same_grant g reported && terminal) eqn:E; [|discriminate].
  intros [= <-]. apply andb_true_iff in E as [K T]. apply same_grant_exact in K. auto.
Qed.

Theorem exact_join_frees_only_the_next_use g :
  settle (Retiring g) g true = Vacant (S (generation g)).
Proof.
  assert (Same : same_grant g g = true) by now apply same_grant_exact.
  simpl. now rewrite Same.
Qed.

Example retiring_peer_keeps_the_last_node_slot_charged :
  let cfg := Policy 2 5 3 in
  let live := Observation 7 11 true in
  let peer := Grant 8 4 9 in
  let retired := settle (retire (Running peer)) peer false in
  start cfg 7 11 8 5 1 (1 + charged retired) live (Vacant 6) = Vacant 6 /\
  start cfg 7 11 8 5 1 (1 + charged (settle retired peer true)) live (Vacant 6) =
    Starting (Grant 8 5 6).
Proof. split; reflexivity. Qed.

Example stale_join_cannot_free_a_new_use :
  let slot := Retiring (Grant 8 5 10) in
  settle slot (Grant 7 5 10) true = slot /\
  settle slot (Grant 8 4 10) true = slot /\
  settle slot (Grant 8 5 9) true = slot.
Proof. repeat split; reflexivity. Qed.

(* A lower limit may stop new grants before it takes effect. It cannot be
   acknowledged as effective until all outstanding grants fit it. *)
Definition accepts_limits cfg pool_charged node_charged :=
  (pool_charged <=? pool_limit cfg) &&
  (base_reserved cfg + node_charged <=? node_limit cfg).

Theorem lowering_limits_requires_backing_for_live_grants cfg p n :
  accepts_limits cfg p n = true <->
  p <= pool_limit cfg /\ base_reserved cfg + n <= node_limit cfg.
Proof. unfold accepts_limits. now rewrite andb_true_iff, !Nat.leb_le. Qed.

Example lower_limit_waits_for_a_join :
  let cfg := Policy 1 4 3 in
  let g := Grant 8 5 10 in
  let s := retire (Running g) in
  accepts_limits cfg 1 (1 + charged s) = false /\
  accepts_limits cfg 1 (1 + charged (settle s g true)) = true.
Proof. split; reflexivity. Qed.
