(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List.

(* The provider may compute a data value. It is not given an append
   address, object identity, receipt generation, or publication authority.
   Correct computation by the trusted provider is a separate premise. *)
Record facts := { input : list nat; value : nat }.

Definition select (predecessor_ok admitted : bool) (live : list nat)
    (prepared : option facts) : option nat :=
  match prepared with
  | Some f =>
      if predecessor_ok && admitted then
        if list_eq_dec Nat.eq_dec live (input f) then Some (value f) else None
      else None
  | None => None
  end.

Theorem no_reuse_before_admission closed live ready :
  select closed false live ready = None.
Proof. destruct ready; destruct closed; reflexivity. Qed.

Theorem no_reuse_after_predecessor_failure admitted live ready :
  select false admitted live ready = None.
Proof. destruct ready; reflexivity. Qed.

Theorem no_reuse_for_a_different_image f live :
  live <> input f -> select true true live (Some f) = None.
Proof.
  intros H. cbn [select andb].
  destruct (list_eq_dec Nat.eq_dec live (input f)) as [E | _].
  - contradiction.
  - reflexivity.
Qed.

Theorem absent_result_permits_stock_path closed admitted live :
  select closed admitted live None = None.
Proof. reflexivity. Qed.

Theorem exact_result_used_when_both_gates_pass f :
  select true true (input f) (Some f) = Some (value f).
Proof.
  cbn [select andb].
  destruct (list_eq_dec Nat.eq_dec (input f) (input f)) as [_ | E].
  - reflexivity.
  - exfalso. apply E. reflexivity.
Qed.

Print Assumptions no_reuse_before_admission.
Print Assumptions no_reuse_after_predecessor_failure.
Print Assumptions no_reuse_for_a_different_image.
Print Assumptions absent_result_permits_stock_path.
Print Assumptions exact_result_used_when_both_gates_pass.
