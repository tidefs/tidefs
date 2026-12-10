(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Coq Require Import Bool List Arith.
Import ListNotations.

(* Split the file into disjoint regions. The validator must establish that an
   editable region is precisely a diagnostic path prefix in ELF .rodata;
   this model does not establish that fact about the compiler's output. *)
Inductive region := Other (bytes : list nat) | Diagnostic (bytes : list nat).
Definition bytes_of (r : region) := match r with Other b | Diagnostic b => b end.
Definition width (r : region) := length (bytes_of r).
Definition acceptable (prefix replacement : list nat) (r : region) :=
  match r with Other _ => true
  | Diagnostic b => (if list_eq_dec Nat.eq_dec b prefix then true else false) &&
                    Nat.eqb (length b) (length replacement)
  end.
Definition replace (replacement : list nat) (r : region) :=
  match r with Other _ => r | Diagnostic _ => Diagnostic replacement end.
Definition rewrite prefix replacement regions :=
  if forallb (acceptable prefix replacement) regions
  then Some (map (replace replacement) regions) else None.
Definition other (r : region) := match r with Other _ => true | _ => false end.

Lemma replace_width : forall prefix replacement r,
  acceptable prefix replacement r = true -> width (replace replacement r) = width r.
Proof.
  intros p t [b|b]; simpl; auto.
  destruct (list_eq_dec Nat.eq_dec b p); simpl; try discriminate.
  intros H; apply Nat.eqb_eq in H; symmetry; exact H.
Qed.

Lemma rewrite_preserves_regions : forall p t rs,
  forallb (acceptable p t) rs = true ->
  map width (map (replace t) rs) = map width rs /\
  filter other (map (replace t) rs) = filter other rs.
Proof.
  intros p t rs; induction rs as [|r rs IH]; simpl; [auto|].
  intros E; apply andb_true_iff in E as [Hr E]. specialize (IH E) as [W F].
  split.
  - rewrite (replace_width p t r Hr), W; reflexivity.
  - destruct r; simpl; rewrite F; reflexivity.
Qed.

Theorem accepted_rewrite_preserves_layout_and_other : forall p t rs out,
  rewrite p t rs = Some out ->
  map width out = map width rs /\ filter other out = filter other rs.
Proof.
  intros p t rs out H; unfold rewrite in H.
  destruct (forallb (acceptable p t) rs) eqn:E; try discriminate.
  inversion H; subst out. now apply (rewrite_preserves_regions p t rs).
Qed.

Theorem rejected_rewrite_is_absent : forall p t rs,
  In false (map (acceptable p t) rs) -> rewrite p t rs = None.
Proof.
  intros p t rs H. apply in_map_iff in H as [r [R Mem]].
  unfold rewrite. destruct (forallb (acceptable p t) rs) eqn:E; auto.
  apply forallb_forall with (x := r) in E; auto. congruence.
Qed.

Print Assumptions accepted_rewrite_preserves_layout_and_other.
Print Assumptions rejected_rewrite_is_absent.
