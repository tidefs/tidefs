From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Fixpoint choose (fuel : nat) (occupied : nat -> bool) (first : nat) : option nat :=
  match fuel with
  | O => None
  | S remaining => if occupied first then choose remaining occupied (S first) else Some first
  end.

Theorem found_candidate_within_fuel : forall fuel occupied first n,
  choose fuel occupied first = Some n ->
  first <= n < first + fuel /\ occupied n = false.
Proof.
  induction fuel; intros occupied first n H; simpl in H; try discriminate.
  destruct (occupied first) eqn:E.
  - specialize (IHfuel _ _ _ H). destruct IHfuel as [[A B] C]. split; auto; lia.
  - inversion H; subst. split; auto; lia.
Qed.

Theorem occupied_window_refuses : forall fuel occupied first,
  (forall n, first <= n < first + fuel -> occupied n = true) ->
  choose fuel occupied first = None.
Proof.
  induction fuel; intros occupied first H; simpl; auto.
  rewrite (H first ltac:(lia)). apply IHfuel. intros n N. apply H. lia.
Qed.

Definition select_or_preserve (selected log : nat) (admitted : option nat) :=
  match admitted with None => (selected, log) | Some next => (next, 0) end.

Theorem exhaustion_preserves_root_and_intents : forall root log,
  select_or_preserve root log None = (root, log).
Proof. reflexivity. Qed.

Print Assumptions found_candidate_within_fuel.
Print Assumptions occupied_window_refuses.
Print Assumptions exhaustion_preserves_root_and_intents.
