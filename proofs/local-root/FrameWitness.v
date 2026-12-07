(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Section Witness.
Context {Placement Image Diagnostic : Type}.
Variables (same_place : forall p q : Placement, {p=q}+{p<>q})
          (same_image : forall a b : Image, {a=b}+{a<>b}).
(* None means the ordinary deterministic structural and digest checks passed.
   The model does not assume distinct images have distinct digests. *)
Variable verify : Placement -> Image -> option Diagnostic.
Definition entry := (Placement * Image)%type.
Definition sound (slot : option entry) :=
  match slot with Some (p, b) => verify p b = None | None => True end.
Definition compare_or_verify (slot : option entry) p b :=
  match slot with Some (q, a) =>
    if same_place p q then if same_image b a then None else verify p b
    else verify p b
  | None => verify p b end.
Theorem equality_refines_verification slot p b : sound slot ->
  compare_or_verify slot p b = verify p b.
Proof. destruct slot as [[q a]|]; simpl; auto. intro H.
  destruct (same_place p q); [subst q|reflexivity].
  destruct (same_image b a); [now subst a|reflexivity]. Qed.
Definition remember old p b := match verify p b with
  | None => Some (p,b) | Some _ => old end.
Theorem successful_replacement_sound old p b : sound old -> sound (remember old p b).
Proof. intro H; unfold remember; destruct (verify p b) eqn:E; simpl; auto. Qed.
(* Read errors (including short final reads) and failed verification stop at the
   same point. Every successful read still supplies its complete current image. *)
Variable read : Placement -> (Diagnostic + Image)%type.
Fixpoint observe (check : Placement -> Image -> option Diagnostic) (xs : list Placement)
  : list Placement * option Diagnostic :=
  match xs with nil => (nil,None) | cons p rest =>
    let r := match read p with inl e => Some e | inr b => check p b end in
    match r with Some e => (cons p nil,Some e) | None =>
      let '(trace, outcome) := observe check rest in (cons p trace,outcome) end end.
Theorem identical_read_prefix_and_failure (slot : Placement -> option entry) xs :
  (forall p, sound (slot p)) ->
  observe (fun p b => compare_or_verify (slot p) p b) xs = observe verify xs.
Proof. intro H; induction xs as [|p rest IH]; simpl; auto.
  destruct (read p); [reflexivity|]. rewrite equality_refines_verification by apply H.
  destruct (verify p i); [reflexivity|now rewrite IH]. Qed.
End Witness.
