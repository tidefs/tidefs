From Stdlib Require Import Arith Bool Lia.

Definition may_reply (frame_matches copy_matches : bool) := frame_matches && copy_matches.

Theorem no_reply_for_other_copy : forall frame_matches,
  may_reply frame_matches false = false.
Proof. now destruct frame_matches. Qed.

Theorem hosted_pairs_fit : forall i count,
  i < count -> count <= 8 -> 2*i < 2*count /\ 2*i+1 < 2*count /\ 2*count <= 16.
Proof. intros. lia. Qed.

Print Assumptions no_reply_for_other_copy.
Print Assumptions hosted_pairs_fit.
