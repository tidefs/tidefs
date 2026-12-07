(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
Require Import NArith Bool Lia.
Local Open Scope N_scope.
(* Arguments are the unsigned bit patterns of signed Linux loff_t values.
   Limit here is the ABI ceiling, not a filesystem's capacity or maxbytes. *)
Definition limit : N := 2^63-1.
Inductive decision := Invalid | TooBig | Range (stop:N).
Definition classify off len :=
  if (limit <? off) || (limit <? len) || (len =? 0) then Invalid
  else if limit - off <? len then TooBig else Range (off + len).
Local Opaque limit.
Lemma range_exact off len stop : classify off len = Range stop <->
  0 < len /\ off+len <= limit /\ stop = off+len.
Proof.
  unfold classify. destruct ((limit <? off) || (limit <? len) || (len =? 0)) eqn:B.
  - rewrite !orb_true_iff, !N.ltb_lt, N.eqb_eq in B. split; [discriminate|lia].
  - rewrite !orb_false_iff, !N.ltb_ge, N.eqb_neq in B.
    destruct (N.ltb_spec (limit-off) len).
    + split; [discriminate|lia].
    + split; [intro Eq; inversion Eq; lia|intros [_ [_ ->]]; reflexivity].
Qed.
Lemma empty_invalid off : classify off 0 = Invalid.
Proof. unfold classify. rewrite N.eqb_refl, Bool.orb_true_r. reflexivity. Qed.
Lemma too_big_exact off len : classify off len = TooBig <->
  off <= limit /\ 0 < len <= limit /\ limit < off+len.
Proof.
  unfold classify. destruct ((limit <? off) || (limit <? len) || (len =? 0)) eqn:B.
  - rewrite !orb_true_iff, !N.ltb_lt, N.eqb_eq in B. split; [discriminate|lia].
  - rewrite !orb_false_iff, !N.ltb_ge, N.eqb_neq in B.
    destruct (N.ltb_spec (limit-off) len); split; intros; try discriminate; try lia; reflexivity.
Qed.
Definition apply_range {S:Type} (update:N -> S -> S) off len (s:S) :=
  match classify off len with Range stop => update stop s | _ => s end.
Lemma refusal_preserves_state S update off len (s:S) :
  (forall n, classify off len <> Range n) -> apply_range update off len s = s.
Proof. unfold apply_range. destruct (classify off len); auto. intro H; exfalso; apply (H stop); reflexivity. Qed.
