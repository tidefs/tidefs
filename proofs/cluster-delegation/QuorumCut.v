(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat Bool Lia.
Require Import WriteHistory.
From Stdlib Require Import Sorting.Sorted.
Import ListNotations.
(* A new round needs two distinct authenticated slots. No delayed response
   from an earlier round counts. Contact is an observation, not an election:
   connected slots need not reply, be up to date, or elect any leader. *)
Inductive replica := One | Two | Three.

(* OpenRaft 0.9.24, fixed filesystem roster. After a self-vote on a
   tick, assume regular ticks, no intervening update and no delay for a
   shorter log. These are intervals, not a bound on election completion. *)
Definition repeat_campaign (slot : replica) (elapsed : nat) :=
  let tick := match slot with One => 150 | Two => 207 | Three => 225 end in
  let low := match slot with One => 420 | Two => 660 | Three => 500 end in
  exists timeout k, low <= timeout < 720 /\ k * tick < timeout /\
    timeout <= elapsed /\ elapsed = S k * tick.

Theorem filesystem_repeat_gap a b x y :
  a <> b -> repeat_campaign a x -> repeat_campaign b y ->
  x + 72 <= y \/ y + 72 <= x.
Proof.
  intros D (u & i & A) (v & j & B).
  destruct a, b; try congruence; lia.
Qed.

Definition reachable (cut origin responder:replica) := origin=cut <-> responder=cut.
Definition fresh (cut origin:replica) (answers:replica->Prop) :=
 (forall r, answers r -> reachable cut origin r) /\
 exists a b, a<>b /\ answers a /\ answers b.
Theorem isolated_cannot_form_quorum cut answers : ~fresh cut cut answers.
Proof. intros [R [a [b [D [A B]]]]]. apply D.
 pose proof (proj1 (R a A) eq_refl). pose proof (proj1 (R b B) eq_refl). congruence. Qed.
Lemma three_slots (cut a b needed:replica) : a<>b -> a<>cut -> b<>cut -> needed<>cut ->
 needed=a \/ needed=b.
Proof. destruct cut,a,b,needed; intuition congruence. Qed.
Theorem rotated_quorum_requires_restored_slot cut old origin answers : old<>cut ->
 fresh cut origin answers -> answers old.
Proof. intros N [R [a [b [D [A B]]]]].
 assert (origin<>cut) as O by (intros E; subst origin; apply (isolated_cannot_form_quorum cut answers); split; eauto 7).
 destruct (three_slots cut a b old D ltac:(intro E; apply O; now apply (proj2 (R a A)))
   ltac:(intro E; apply O; now apply (proj2 (R b B))) N) as [Ea|Eb]; subst old; assumption. Qed.
(* Receipt lookup is solely over an applied history. An exact durable decision
   can survive log extension even when its holder cannot form a fresh quorum. *)
Theorem replay_without_fresh_authority cut answers actual key hash history later receipt :
 recover actual key hash history=Some receipt ->
 recover actual key hash (history++later)=Some receipt /\ ~fresh cut cut answers.
Proof. split; eauto using historical_reply_persists, isolated_cannot_form_quorum. Qed.

(* One admitted read check uses one deadline, including queueing and all
   attempts. Only insufficient rounds can precede a fresh success. The
   prefix contributes neither votes nor an applied floor. *)
Inductive check_outcome :=
 | Confirmed (answers:replica->Prop) (floor applied:nat)
 | Insufficient
 | Rejected.
Definition authorized_check cut origin (deadline elapsed:nat) (rounds:list check_outcome) :=
 exists count a f i, rounds = repeat Insufficient count ++ [Confirmed a f i] /\
   fresh cut origin a /\ f<=i /\ elapsed<deadline.
Theorem rechecked_read_uses_one_fresh_applied_round cut origin deadline elapsed misses a f i :
 authorized_check cut origin deadline elapsed (repeat Insufficient misses ++ [Confirmed a f i]) ->
 fresh cut origin a /\ f<=i /\ elapsed<deadline.
Proof.
 intros (count & votes & floor & applied & E & Q & A & T).
 assert (X : Confirmed a f i = Confirmed votes floor applied).
 { apply (f_equal (fun l => last l Rejected)) in E. now rewrite !last_last in E. }
 now inversion X; subst.
Qed.
Theorem rechecked_read_refuses_isolated_or_expired cut origin deadline elapsed rounds :
 (origin=cut \/ deadline<=elapsed) ->
 ~authorized_check cut origin deadline elapsed rounds.
Proof. intros [->|L] (count & a & f & i & S & Q & A & T).
 - exact (isolated_cannot_form_quorum cut a Q).
 - exact (Nat.lt_irrefl _ (Nat.lt_le_trans _ _ _ T L)). Qed.
Theorem rejected_read_cannot_recheck cut origin deadline elapsed rounds :
 In Rejected rounds -> ~authorized_check cut origin deadline elapsed rounds.
Proof.
 intros R (count & a & f & i & -> & _).
 apply in_app_or in R as [R|R].
 - now apply repeat_spec in R.
 - simpl in R. intuition discriminate.
Qed.

(* These extra start times apply only to the zero-byte inode check, not
   to sync, pathname lookup or data reads. Time is measured in ms from
   before the first sweep. The extra deadline does not bound that sweep
   or the edit following a successful check. *)
Definition inode_rechecks := [250; 1750; 2500; 4000].
Definition inode_recheck_deadline := 4500.

Theorem inode_rechecks_strictly_before_deadline :
  StronglySorted lt inode_rechecks /\
  Forall (fun ms => ms < inode_recheck_deadline) inode_rechecks.
Proof. unfold inode_rechecks, inode_recheck_deadline.
  repeat first [solve [apply Nat.ltb_lt; vm_compute; reflexivity] | constructor].
Qed.

(* The inode check consumes one extra sweep only after an insufficient
   round, never after rejection or a decision. *)
Inductive edit_check (cut origin:replica) (deadline elapsed:nat) :
  nat -> list check_outcome -> Prop :=
 | EditConfirmed left a f i : fresh cut origin a -> f <= i -> elapsed < deadline ->
     edit_check cut origin deadline elapsed left [Confirmed a f i]
 | EditRechecked left tail : edit_check cut origin deadline elapsed left tail ->
     edit_check cut origin deadline elapsed (S left) (Insufficient :: tail).

Theorem edit_check_bounded_and_fresh cut origin elapsed rounds :
 edit_check cut origin inode_recheck_deadline elapsed (length inode_rechecks) rounds ->
 length rounds <= 5 /\ authorized_check cut origin inode_recheck_deadline elapsed rounds.
Proof.
 change (edit_check cut origin inode_recheck_deadline elapsed 4 rounds ->
         length rounds <= S 4 /\ authorized_check cut origin inode_recheck_deadline elapsed rounds).
 generalize 4 as left. intros left H. induction H as [left a f i Q A T | left tail H [L P]].
 - split; [simpl; lia|]. exists 0, a, f, i. auto.
 - split; [simpl; lia|]. destruct P as (count & a & f & i & -> & P).
   exists (S count), a, f, i. simpl. auto.
Qed.

(* One extra member receives replication but supplies no voting evidence.
   A quorum is still selected solely from the three original voter IDs. *)
Inductive participant := VoterSlot (slot : replica) | Candidate.
Definition voter_majority (answers : participant -> Prop) :=
 exists a b, a <> b /\ answers (VoterSlot a) /\ answers (VoterSlot b).

Theorem learner_cannot_complete_minority answers slot :
 (forall v, answers (VoterSlot v) -> v = slot) -> ~ voter_majority answers.
Proof. intros H (a & b & NE & A & B). apply NE. now rewrite (H a A), (H b B). Qed.

(* OpenRaft may start an egress task for its effective (uncommitted)
   membership. A sender uses the applied admission, not that task, for access. *)
Definition learner_egress (applied : option nat) candidate authenticated : Prop :=
 applied = Some candidate /\ authenticated = true.

Theorem learner_egress_needs_committed_exact_identity applied proposed candidate authenticated :
 applied <> Some proposed -> proposed = candidate ->
 ~ learner_egress applied candidate authenticated.
Proof. intros NE -> [H _]. now apply NE. Qed.

Definition admit_once (applied : option nat) candidate :=
 match applied with None => Some candidate | Some _ => applied end.

Theorem learner_admission_cannot_replace_the_first first next :
 admit_once (Some first) next = Some first.
Proof. reflexivity. Qed.

Definition operator_may_admit operator exact_seal verified_leaf : Prop :=
 operator = true /\ exact_seal = true /\ verified_leaf = true.

Theorem invalid_learner_leaf_cannot_admit operator exact_seal :
 ~ operator_may_admit operator exact_seal false.
Proof. intros (_ & _ & H). discriminate. Qed.

(* The candidate records no new epoch. Its identity is the exact learner
   admission, and the reported closure is from the applied member, not the
   replication cursor. A frontier identifies both the log position and root. *)
Record learner_frontier := LearnerFrontier {
 learner_admission : nat;
 learner_hold : nat;
 learner_term : nat;
 learner_index : nat;
 learner_root : nat
}.
Definition same_frontier a b :=
 (learner_admission a =? learner_admission b) &&
 (learner_hold a =? learner_hold b) &&
 (learner_term a =? learner_term b) &&
 (learner_index a =? learner_index b) &&
 (learner_root a =? learner_root b).

Definition learner_ready (before after : participant -> Prop) authenticated closed
    expected reported final : Prop :=
 voter_majority before /\ voter_majority after /\ authenticated = true /\ closed = true /\
 same_frontier expected reported = true /\ same_frontier expected final = true.

Lemma frontier_equality a b : same_frontier a b = true -> b = a.
Proof.
 destruct a, b. unfold same_frontier; simpl. intros E.
 repeat rewrite andb_true_iff in E. destruct E as ((((A & H) & T) & I) & R).
 apply Nat.eqb_eq in A, H, T, I, R. now subst.
Qed.

Theorem learner_ready_requires_identical_applied_closure before after auth held expected report final :
 learner_ready before after auth held expected report final ->
 voter_majority before /\ voter_majority after /\ auth = true /\ held = true /\
 report = expected /\ final = expected.
Proof.
 intros (B & A & Auth & H & R & F). repeat split; auto using frontier_equality.
Qed.
