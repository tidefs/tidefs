From Stdlib Require Import List Arith Bool.
Import ListNotations.

Definition admit {A} (limit : nat) (waiting : list A) (request : A) :=
  if length waiting <? limit then waiting ++ [request] else waiting.

Theorem admission_is_bounded : forall A limit (waiting : list A) request,
  length waiting <= limit -> length (admit limit waiting request) <= limit.
Proof.
  intros A limit waiting request H. unfold admit.
  destruct (length waiting <? limit) eqn:E; [|exact H].
  apply Nat.ltb_lt in E. rewrite length_app. simpl. now rewrite Nat.add_1_r.
Qed.

Definition next {A} (aborted : A -> bool) (active limit : nat) (waiting : list A) :=
  if active <? limit then hd_error (filter (fun row => negb (aborted row)) waiting)
  else None.

Theorem saturated_admission_does_not_dispatch : forall A aborted active limit (waiting : list A),
  limit <= active -> next aborted active limit waiting = None.
Proof. intros. unfold next. now rewrite (proj2 (Nat.ltb_ge _ _) H). Qed.

Theorem dispatch_preserves_live_fifo_head : forall A aborted active limit (row : A) rest,
  active < limit -> aborted row = false -> next aborted active limit (row :: rest) = Some row.
Proof. intros. unfold next. rewrite (proj2 (Nat.ltb_lt _ _) H). simpl. now rewrite H0. Qed.

Print Assumptions admission_is_bounded.
Print Assumptions saturated_admission_does_not_dispatch.
Print Assumptions dispatch_preserves_live_fifo_head.
