(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List PeanoNat.
Require Import WriteHistory.
(* A new round needs two distinct authenticated slots. No delayed response
   from an earlier round counts. Contact is an observation, not an election:
   connected slots need not reply, be up to date, or elect any leader. *)
Inductive replica := One | Two | Three.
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

(* A read check has one admission deadline, including the queue and both
   attempts. Raft supplies the outcome: only an insufficient quorum allows a
   new probe. Neither the old replies nor its applied floor carry over. *)
Inductive check_outcome :=
 | Confirmed (answers:replica->Prop) (floor applied:nat)
 | Insufficient
 | Rejected.
Inductive selected_check : check_outcome -> check_outcome -> check_outcome -> Prop :=
 | confirmed_first a f i next :
   selected_check (Confirmed a f i) next (Confirmed a f i)
 | confirmed_second a f i :
   selected_check Insufficient (Confirmed a f i) (Confirmed a f i).
Definition authorized_check cut origin (deadline elapsed:nat) first next :=
 exists a f i, selected_check first next (Confirmed a f i) /\
   fresh cut origin a /\ f<=i /\ elapsed<deadline.
Theorem rechecked_read_uses_one_fresh_applied_round cut origin deadline elapsed first next :
 authorized_check cut origin deadline elapsed first next ->
 exists a f i, fresh cut origin a /\ f<=i /\ elapsed<deadline /\
   (first=Confirmed a f i \/ (first=Insufficient /\ next=Confirmed a f i)).
Proof. intros (a & f & i & S & Q & A & T). exists a, f, i.
 inversion S; subst; intuition. Qed.
Theorem rechecked_read_refuses_isolated_or_expired cut origin deadline elapsed first next :
 (origin=cut \/ deadline<=elapsed) ->
 ~authorized_check cut origin deadline elapsed first next.
Proof. intros [->|L] (a & f & i & S & Q & A & T).
 - exact (isolated_cannot_form_quorum cut a Q).
 - exact (Nat.lt_irrefl _ (Nat.lt_le_trans _ _ _ T L)). Qed.
Theorem rejected_read_cannot_recheck cut origin deadline elapsed next :
 ~authorized_check cut origin deadline elapsed Rejected next.
Proof. intros (a & f & i & S & _). inversion S. Qed.
