(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

Inductive state := Owner | Reserved | Offered | Written | Joined | Durable | Selected | Fenced.
Inductive edge : state -> state -> Prop :=
| reserve : edge Owner Reserved
| post : edge Reserved Offered
| write_complete : edge Offered Written
| exact_body_join : edge Written Joined
| strict_barrier : edge Joined Durable
| publish_receipt : edge Durable Selected
| no_send : edge Reserved Owner
| abandon s : edge s Fenced.

Definition may_publish s := match s with Durable => true | _ => false end.
Definition may_reuse s := match s with Owner => true | _ => false end.

Theorem no_receipt_before_strict_barrier s : edge s Selected -> s = Durable.
Proof. intro H. inversion H. reflexivity. Qed.
Theorem written_is_not_published : may_publish Written = false.
Proof. reflexivity. Qed.
Theorem uncertain_slot_is_not_reusable : may_reuse Fenced = false.
Proof. reflexivity. Qed.
Theorem clean_refusal_only_before_post s : edge s Owner -> s = Reserved.
Proof. intro H. inversion H. reflexivity. Qed.
Print Assumptions no_receipt_before_strict_barrier.
Print Assumptions written_is_not_published.
Print Assumptions uncertain_slot_is_not_reusable.
Print Assumptions clean_refusal_only_before_post.
