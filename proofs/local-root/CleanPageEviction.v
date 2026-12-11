(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Bool Arith.
Import ListNotations.
Section Eviction.
Variable Key : Type.
Variable eqkey : Key -> Key -> bool.
Variable eligible : Key -> bool.
Definition clean_order := filter eligible.
Definition victim (ages : list Key) := hd_error (clean_order ages).
Definition unlink (p : Key) := filter (fun k => negb (eqkey p k)).
Definition touch p ages := unlink p ages ++ [p].
Theorem oldest_eligible_victim ages : victim ages = find eligible ages.
Proof. induction ages as [|p ages IH]; [reflexivity|].
  unfold victim, clean_order in *. simpl. destruct (eligible p); auto.
Qed.
Theorem removing_page_preserves_clean_order p ages :
  clean_order (unlink p ages) = unlink p (clean_order ages).
Proof. induction ages as [|k ages IH]; [reflexivity|].
  unfold clean_order, unlink in *. simpl.
  destruct (negb (eqkey p k)) eqn:H1, (eligible k) eqn:H2; simpl; try rewrite H1; try rewrite H2; now rewrite IH.
Qed.
Theorem touching_page_preserves_clean_order p ages :
  clean_order (touch p ages) = unlink p (clean_order ages) ++ clean_order [p].
Proof. unfold touch, clean_order. rewrite filter_app. f_equal.
  apply removing_page_preserves_clean_order.
Qed.
Theorem never_evict_ineligible ages key : victim ages = Some key -> eligible key = true.
Proof. rewrite oldest_eligible_victim. intro H. apply find_some in H. exact (proj2 H). Qed.
End Eviction.
Print Assumptions oldest_eligible_victim.
Print Assumptions touching_page_preserves_clean_order.
Print Assumptions never_evict_ineligible.
