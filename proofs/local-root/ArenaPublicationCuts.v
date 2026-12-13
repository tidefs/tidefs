(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.

(* One transition on otherwise readable media. Each selector slot contains
   its authentic predecessor or its authentic adjacent successor. This
   submodel excludes torn selector copies; it allows missing body/pages. *)
Record Media := media {
  witness : bool;
  first_normal : bool;
  second_normal : bool;
  root : bool;
  pages : bool;
  body : bool;
}.

Definition closed m := root m && pages m && body m.
Definition chooses_successor m := first_normal m || second_normal m.
Inductive Outcome := Predecessor | Successor | Refuse.
Definition recover m :=
  if chooses_successor m then if closed m then Successor else Refuse else Predecessor.

Definition prepared m := witness m = true /\ closed m = true.
Definition ordered m := first_normal m || second_normal m = true -> prepared m.

Theorem complete_or_predecessor_under_order m :
  ordered m -> recover m <> Refuse.
Proof.
  unfold ordered, prepared, recover, chooses_successor.
  destruct (first_normal m || second_normal m); simpl.
  - intros H. destruct (H eq_refl) as [_ C]. now rewrite C.
  - discriminate.
Qed.

Theorem ack_after_exact_convergence m :
  prepared m -> first_normal m = true -> second_normal m = true -> recover m = Successor.
Proof.
  unfold prepared, recover, chooses_successor. intros [_ C] A B. now rewrite A, B, C.
Qed.

(* The application has not been acknowledged. Without the preparation
   order, a writable cache may persist witness and one normal before a
   whole body. The selector still authenticates that newer choice. *)
Definition early_selector := media true true false true true false.
Theorem deleting_prepare_order_can_make_predecessor_unavailable :
  chooses_successor early_selector = true /\ recover early_selector = Refuse.
Proof. split; reflexivity. Qed.

(* Acknowledging after issuing, rather than persisting, the normals permits
   this cut. The predecessor copies still agree; witness is not authority. *)
Definition lost_normals := media true false false true true true.
Theorem acknowledging_unpersisted_normals_can_lose_the_write :
  prepared lost_normals /\ recover lost_normals = Predecessor.
Proof. repeat split. Qed.

(* Both normals can persist before a candidate body, or a previously
   durable body can later be lost. Their images are identical in this
   observation model. The latter must refuse rather than roll back. *)
Definition early_convergence := media true true true true true false.
Definition after_ack_body_loss := media true true true true true false.
Theorem selector_and_digest_alone_cannot_disambiguate (decision : Media -> Outcome) :
  decision early_convergence = Predecessor -> decision after_ack_body_loss <> Refuse.
Proof. intros H. change (decision early_convergence <> Refuse). now rewrite H. Qed.

Print Assumptions complete_or_predecessor_under_order.
Print Assumptions ack_after_exact_convergence.
Print Assumptions deleting_prepare_order_can_make_predecessor_unavailable.
Print Assumptions acknowledging_unpersisted_normals_can_lose_the_write.
Print Assumptions selector_and_digest_alone_cannot_disambiguate.
