(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Bool.Bool Arith.PeanoNat.
Require FileEnd.
(* Only the adapter knows what it installed for a wire handle. ROOT is the
   sole directory. Reuse file completion's ownership rule for regular files. *)
Definition by_target {H A} (present: A -> (H->A) -> A) (choose:A->A->A)
   (bare:A) (directory file:H->A) := present bare (fun h=>choose (directory h) (file h)).
Section Slots.
Context {H M:Type} (root node:nat).
Inductive slot := Directory | File (owner:nat) (mode:M).
Variable slots:H->option slot.
Definition directory h := match slots h with Some Directory=>true | _=>false end.
Definition file h := match FileEnd.select root node (match slots h with Some (File n m)=>Some(n,m)|_=>None end) with Some _=>true|_=>false end.
Definition admits (fh:option H) := by_target (fun bare some=>match fh with None=>bare|Some h=>some h end)
 (fun d f=>if Nat.eqb node root then d else f) true directory file.
Theorem bare_inspects : admits None=true.
Proof. reflexivity. Qed.
Theorem explicit_exact h : admits (Some h)=true <-> (node=root /\ slots h=Some Directory) \/
 (node<>root /\ node<>0 /\ exists mode,slots h=Some (File node mode)).
Proof.
 unfold admits,by_target. destruct (Nat.eqb_spec node root) as [R|N].
 - unfold directory;destruct (slots h) as [[|n m]|];intuition congruence.
 - unfold file. destruct (slots h) as [[|n m]|] eqn:S.
   + split;[discriminate|intros [(R&E)|(_&_&z&E)];congruence].
   + destruct (FileEnd.select root node (Some (n,m))) as [[o v]|] eqn:F.
     * apply FileEnd.selects_file in F as (P&O&Z&_);inversion P;subst;intuition eauto.
     * split;[discriminate|intros [(R&_)|(_&Z&v&E)];[congruence|]].
       inversion E;subst. assert (FileEnd.select root node (Some(node,v))=Some(node,v)) by (apply FileEnd.selects_file;auto);congruence.
   + split;[discriminate|intros [(R&E)|(_&_&z&E)];congruence].
Qed.
End Slots.
