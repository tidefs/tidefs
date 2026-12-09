(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)

(* One selected Pool owner admits a dataset-scoped source inode version.
   Admission accepts only an exact, validated layout. The successful check
   owns those bytes through the capacity and accounting checks; no action in
   that interval replaces the source key or switches its Pool or dataset.
   This is not a claim that a later device read could not independently fail.
   The same serial continuation still verifies every materialized leaf and
   returns its write/publication result; the model does not prove that code. *)
Section SourceLayout.
Context {Error Layout Result : Type}.
Variables admission reread : Error + Layout.
Variable ready : Error + unit.
Variable serial : Layout -> Error + Result.

Definition reuse_layout : Error + Result :=
  match admission, ready with
  | inl e, _ | _, inl e => inl e
  | inr layout, inr tt => serial layout
  end.

Definition repeat_layout_read : Error + Result :=
  match admission, ready with
  | inl e, _ | _, inl e => inl e
  | inr _, inr tt =>
      match reread with inl e => inl e | inr layout => serial layout end
  end.

Theorem reuse_passes_the_admitted_layout layout :
  admission = inr layout -> ready = inr tt -> reuse_layout = serial layout.
Proof. intros H G. now unfold reuse_layout; rewrite H, G. Qed.

Theorem reuse_matches_a_successful_exact_reread layout :
  admission = inr layout -> ready = inr tt -> reread = inr layout ->
  reuse_layout = repeat_layout_read.
Proof. intros H G R. now unfold reuse_layout, repeat_layout_read; rewrite H, G, R. Qed.

Theorem reuse_propagates_admission_refusal e :
  admission = inl e -> reuse_layout = inl e.
Proof. intros H. now unfold reuse_layout; rewrite H. Qed.

Theorem reuse_propagates_capacity_or_accounting_refusal layout e :
  admission = inr layout -> ready = inl e -> reuse_layout = inl e.
Proof. intros H G. now unfold reuse_layout; rewrite H, G. Qed.
End SourceLayout.

Print Assumptions reuse_passes_the_admitted_layout.
Print Assumptions reuse_matches_a_successful_exact_reread.
Print Assumptions reuse_propagates_admission_refusal.
Print Assumptions reuse_propagates_capacity_or_accounting_refusal.
