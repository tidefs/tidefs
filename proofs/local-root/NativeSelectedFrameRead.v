(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List Arith Bool.
Import ListNotations.
Open Scope bool_scope.

(* The provider either reads the whole selected physical interval or fails.
   Compare the exact envelope and authenticate the exact body before it can
   reach the callback. Nothing here proves that Linux supplied fresh bytes,
   the digest implementation, or the absence of digest collisions. *)
Section SelectedFrame.
Context {Byte Digest : Type}.
Variable envelope_equal : list Byte -> list Byte -> bool.
Variable body_digest : list Byte -> Digest.
Variable digest_equal : Digest -> Digest -> bool.
Hypothesis envelope_exact : forall x y, envelope_equal x y = true -> x = y.
Hypothesis digest_exact : forall x y, digest_equal (body_digest x) (body_digest y) = true -> x = y.

Definition select (head body tail : list Byte) (sample : option (list Byte)) :=
  match sample with
  | Some bytes =>
      let prefix := firstn (length head) bytes in
      let rest := skipn (length head) bytes in
      let payload := firstn (length body) rest in
      let suffix := skipn (length body) rest in
      if envelope_equal prefix head && envelope_equal suffix tail &&
         digest_equal (body_digest payload) (body_digest body)
      then Some payload else None
  | None => None
  end.

Theorem selected_frame_exact head body tail sample payload :
  select head body tail sample = Some payload ->
  sample = Some (head ++ body ++ tail) /\ payload = body.
Proof.
  destruct sample as [bytes|]; simpl; [|discriminate].
  remember (firstn (length head) bytes) as prefix eqn:P.
  remember (skipn (length head) bytes) as rest eqn:R.
  remember (firstn (length body) rest) as middle eqn:M.
  remember (skipn (length body) rest) as suffix eqn:S.
  destruct (envelope_equal prefix head && envelope_equal suffix tail &&
      digest_equal (body_digest middle) (body_digest body))%bool eqn:C; [|discriminate].
  intros H; inversion H; subst payload.
  apply Bool.andb_true_iff in C as [E D].
  apply Bool.andb_true_iff in E as [A B].
  apply envelope_exact in A, B; apply digest_exact in D.
  assert (prefix ++ rest = bytes) as Full by (rewrite P, R; apply firstn_skipn).
  assert (middle ++ suffix = rest) as Later by (rewrite M, S; apply firstn_skipn).
  subst prefix middle suffix. split; [f_equal; congruence | exact D].
Qed.

Theorem reject_incomplete_or_changed head body tail sample :
  sample <> Some (head ++ body ++ tail) -> select head body tail sample = None.
Proof.
  intros H. destruct (select head body tail sample) as [payload|] eqn:E; [|reflexivity].
  apply selected_frame_exact in E as [F _]. contradiction.
Qed.
End SelectedFrame.

Print Assumptions selected_frame_exact.
Print Assumptions reject_incomplete_or_changed.
