(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool List Lia.
Import ListNotations.

(* The owner has unchanged indexed locations and a separate first receipt
   observation. This models the acceptance of the bytes actually observed;
   a positioned read is not an atomic media snapshot. *)
Section Verify.
  Context {byte : Type}.
  Variable receipt_ok payload_ok : list byte -> bool.
  Variable wire_eq : list byte -> list byte -> bool.

  Definition separate first payload final :=
    receipt_ok first && payload_ok payload && receipt_ok final && wire_eq first final.

  Definition adjacent first body_len receipt_len (read : option (list byte)) :=
    match read with
    | Some bytes => (length bytes =? body_len + receipt_len) &&
        separate first (firstn body_len bytes) (skipn body_len bytes)
    | None => false
    end.

  Theorem exact_split_preserves_both_checks first payload final :
    adjacent first (length payload) (length final) (Some (payload ++ final)) =
    separate first payload final.
  Proof.
    unfold adjacent. rewrite app_length, Nat.eqb_refl. simpl.
    rewrite firstn_app, firstn_all, skipn_app, skipn_all, Nat.sub_diag. simpl.
    now rewrite app_nil_r.
  Qed.

  Theorem damaged_component_refuses first payload final :
    receipt_ok first = false \/ payload_ok payload = false \/ receipt_ok final = false \/
    wire_eq first final = false ->
    adjacent first (length payload) (length final) (Some (payload ++ final)) = false.
  Proof.
    rewrite exact_split_preserves_both_checks. unfold separate.
    intros [H | [H | [H | H]]]; rewrite H; destruct (receipt_ok first),
      (payload_ok payload), (receipt_ok final); reflexivity.
  Qed.

  Theorem incomplete_window_refuses first body_len receipt_len bytes :
    length bytes <> body_len + receipt_len ->
    adjacent first body_len receipt_len (Some bytes) = false.
  Proof. intro H. apply Nat.eqb_neq in H. unfold adjacent. now rewrite H. Qed.
End Verify.

Definition admit_window start payload final limit cap :=
  (payload <=? cap) && (final <=? cap) && (start + payload + final <=? limit).

Theorem admitted_read_covers_only_bounded_pair start payload final limit cap :
  admit_window start payload final limit cap = true ->
  payload + final <= 2 * cap /\ forall i, i < payload + final -> start + i < limit.
Proof.
  unfold admit_window. intros H. apply andb_true_iff in H as [H E].
  apply andb_true_iff in H as [A B]. apply Nat.leb_le in A, B, E. split; lia.
Qed.

Print Assumptions exact_split_preserves_both_checks.
Print Assumptions damaged_component_refuses.
Print Assumptions incomplete_window_refuses.
Print Assumptions admitted_read_covers_only_bounded_pair.
