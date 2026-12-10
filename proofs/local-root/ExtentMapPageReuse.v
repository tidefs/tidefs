(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List.
Import ListNotations.
Section Pages.
Context {key byte : Type}.
(* Bindings model already receipt-checked immutable bodies. The model assumes
   that keys cannot collide and that the signed root orders its references. *)
Definition store := key -> option (list byte).
Fixpoint read_pages (s : store) (keys : list key) : option (list byte) :=
  match keys with
  | [] => Some []
  | k :: ks => match s k, read_pages s ks with
               | Some p, Some ps => Some (p ++ ps) | _, _ => None end
  end.
Theorem exact_reassembly (s : store) keys parts :
  Forall2 (fun k p => s k = Some p) keys parts ->
  read_pages s keys = Some (concat parts).
Proof. induction 1; simpl; auto. now rewrite H, IHForall2. Qed.
Theorem missing_page_refuses (s : store) keys k :
  In k keys -> s k = None -> read_pages s keys = None.
Proof. induction keys as [|a ks IH]; simpl; intros Hin Hnone; [contradiction|].
  destruct Hin as [->|Hin]; [now rewrite Hnone|].
  rewrite (IH Hin Hnone). now destruct (s a). Qed.
Theorem reuse_preserves_view (s t : store) keys :
  (forall k, In k keys -> t k = s k) -> read_pages t keys = read_pages s keys.
Proof. induction keys as [|a ks IH]; simpl; intros Stable; auto.
  rewrite (Stable a (or_introl eq_refl)), IH; auto. Qed.
End Pages.

(* Vacancy selects a transaction number for birth-addressed metadata. A page
   key does not change with that number. The separate immutable batch check
   must accept an existing page only with exact receipt-verified bytes. *)
From Stdlib Require Import Bool.
Section Staging.
Variable key : Type.
Variable vacant exact : key -> bool.
Definition admits_page k := vacant k || exact k.
Theorem staging_preserves_occupied_pages births pages :
  forallb vacant births && forallb admits_page pages = true ->
  (forall k, In k births -> vacant k = true) /\
  (forall k, In k pages -> vacant k = false -> exact k = true).
Proof.
  rewrite andb_true_iff. intros [B P].
  rewrite forallb_forall in B, P. split; [exact B|].
  intros k Hk E. specialize (P k Hk). unfold admits_page in P.
  now rewrite E in P.
Qed.
End Staging.
