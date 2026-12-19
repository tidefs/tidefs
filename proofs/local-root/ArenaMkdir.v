(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Arith.PeanoNat Lia.
Open Scope bool_scope.


(* One flat namespace frame, two inode point edits, one selecting root.
   Each point edit uses at most nine pages. The allocator's slot inventory,
   directory stream rules, frame checks, and selector/media proof are external. *)
Definition edit_pages := 1 + 2 * 9 + 1.
Definition control_pages := 20.
Definition max_names := 14.

Record Image := image {
  namespace_id : nat;
  inode_id : nat;
  parent_id : nat;
  retained_id : nat;
}.

Definition replace live token := image token token token (retained_id live).

Record Owner := owner {
  selected : Image;
  grant : option nat;
  fenced : bool;
}.

(* No file placements or other publications coexist with the namespace
   grant in this slice. The caller validates absence and parent identity. *)
Definition admit s token free names (idle valid : bool) :=
  match grant s with
  | Some _ => s
  | None =>
      if negb (fenced s) && idle && valid && (names <? max_names)
         && (edit_pages + control_pages <=? free)
      then owner (selected s) (Some token) false else s
  end.

Definition collect s token (exact selected_on_media : bool) :=
  match grant s with
  | Some held =>
      if negb (fenced s) && (held =? token) then
        if exact && selected_on_media then (owner (replace (selected s) token) None false, true)
        else (owner (selected s) (grant s) true, false)
      else (s, false)
  | None => (s, false)
  end.

(* This assumes the existing selector recovers a checked whole root, or
   refuses. It does not claim that a failed call could not have selected. *)
Definition replay live token (cut : bool) := if cut then replace live token else live.

Theorem one_page_short_preserves_owner live token names idle valid free :
  free < edit_pages + control_pages ->
  admit (owner live None false) token free names idle valid = owner live None false.
Proof.
  intro H. apply Nat.leb_gt in H. cbv -[Nat.leb Nat.ltb] in *.
  rewrite H. now destruct idle, valid, (names <? 14).
Qed.

Theorem exact_fit_preserves_control live token names :
  names < max_names ->
  admit (owner live None false) token (edit_pages + control_pages) names true true =
    owner live (Some token) false /\
  edit_pages + control_pages - edit_pages = control_pages.
Proof.
  intro H. apply Nat.ltb_lt in H.
  cbv -[Nat.ltb] in *. rewrite H. split; reflexivity.
Qed.

Theorem busy_admission_keeps_live_state live token free names valid :
  admit (owner live None false) token free names false valid = owner live None false.
Proof. reflexivity. Qed.

Theorem publication_error_fences_without_reply live token exact media :
  (exact && media = false)%bool ->
  collect (owner live (Some token) false) token exact media =
  (owner live (Some token) true, false).
Proof. cbv -[Nat.eqb]. rewrite Nat.eqb_refl. now destruct exact, media. Qed.

Theorem success_requires_complete_image s token exact media :
  snd (collect s token exact media) = true ->
  exact = true /\ media = true /\
  selected (fst (collect s token exact media)) = replace (selected s) token /\
  grant (fst (collect s token exact media)) = None.
Proof.
  destruct s as [live [held|] failed]; cbn [collect grant fenced]; [|discriminate].
  destruct failed, (held =? token); destruct exact, media; simpl; try discriminate; auto.
Qed.

Theorem cut_keeps_parent_and_child_together live token cut :
  replay live token cut = live \/ replay live token cut = replace live token.
Proof. destruct cut; simpl; auto. Qed.

Theorem replay_preserves_retained_namespace live token cut :
  retained_id (replay live token cut) = retained_id live.
Proof. now destruct cut. Qed.

Print Assumptions one_page_short_preserves_owner.
Print Assumptions exact_fit_preserves_control.
Print Assumptions busy_admission_keeps_live_state.
Print Assumptions publication_error_fences_without_reply.
Print Assumptions success_requires_complete_image.
Print Assumptions cut_keeps_parent_and_child_together.
Print Assumptions replay_preserves_retained_namespace.
