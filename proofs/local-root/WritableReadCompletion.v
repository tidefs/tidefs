(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith Bool.

(* The retained binding is checked under its registry mutex. The raw
   gate is sampled once, while this binding cannot change. A runtime
   fence, sampled next, is monotone for this particular owner. *)
Record authority := Authority {
  exact_binding : bool;
  checked_payload : bool;
  raw_open_at_sample : bool;
  runtime_fenced_at_raw_sample : bool;
  runtime_fenced_at_reply_check : bool
}.

Definition valid_at_raw_sample a :=
  exact_binding a && checked_payload a && raw_open_at_sample a
    && negb (runtime_fenced_at_raw_sample a).

Definition fast_reply a :=
  exact_binding a && checked_payload a && raw_open_at_sample a
    && negb (runtime_fenced_at_reply_check a).

Theorem fast_reply_has_authority_at_raw_sample a :
  (runtime_fenced_at_raw_sample a = true -> runtime_fenced_at_reply_check a = true) ->
  fast_reply a = true -> valid_at_raw_sample a = true.
Proof.
  destruct a as [binding payload raw before after].
  destruct binding, payload, raw, before, after; simpl; intros H A;
    try discriminate; try reflexivity.
  specialize (H eq_refl). discriminate.
Qed.

Theorem withdrawn_binding_uses_guarded_path a :
  exact_binding a = false -> fast_reply a = false.
Proof. unfold fast_reply; intros H; rewrite H; reflexivity. Qed.

Theorem closed_raw_gate_uses_guarded_path a :
  raw_open_at_sample a = false -> fast_reply a = false.
Proof. unfold fast_reply; intros H; rewrite H; now rewrite !andb_false_r. Qed.

Theorem runtime_fence_uses_guarded_path a :
  runtime_fenced_at_reply_check a = true -> fast_reply a = false.
Proof. unfold fast_reply; intros H; rewrite H; now rewrite andb_false_r. Qed.

Print Assumptions fast_reply_has_authority_at_raw_sample.
Print Assumptions withdrawn_binding_uses_guarded_path.
Print Assumptions closed_raw_gate_uses_guarded_path.
Print Assumptions runtime_fence_uses_guarded_path.
