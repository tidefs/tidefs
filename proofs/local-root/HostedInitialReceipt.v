From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

Definition may_reply (copies : list nat) (chosen : nat) (binding : bool) :=
  (length copies =? 3) && forallb (Nat.eqb chosen) copies && binding.

Theorem complete_matching_copies : forall copies chosen binding,
  may_reply copies chosen binding = true ->
  length copies = 3 /\ (forall copy, In copy copies -> copy = chosen) /\ binding = true.
Proof.
  intros copies chosen binding H. unfold may_reply in H.
  apply andb_true_iff in H as [H Hb]; apply andb_true_iff in H as [Hn Hc].
  apply Nat.eqb_eq in Hn.
  pose proof (proj1 (forallb_forall (Nat.eqb chosen) copies) Hc) as Hall.
  split; [assumption|]. split; [|assumption].
  intros copy Hin. specialize (Hall copy Hin). apply Nat.eqb_eq in Hall. symmetry. exact Hall.
Qed.

Print Assumptions complete_matching_copies.
