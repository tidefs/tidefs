(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import List NArith Bool Strings.String.
Import ListNotations.
Local Open Scope N_scope.
Inductive op := WriteOp | ResizeOp | RenameOp | LinkOp | UnlinkOp | CreateOp.
Definition bit o : N := match o with WriteOp=>1 | ResizeOp=>2 | RenameOp=>4 | LinkOp=>8 | UnlinkOp=>16 | CreateOp=>32 end.
Fixpoint grants (xs:list op) := match xs with []=>0 | x::rest=>N.lor (bit x) (grants rest) end.
Inductive guard := Nonempty | Subset | Both (a b:guard).
Fixpoint eval (g requested:N) e := match e with Nonempty=>negb (requested =? 0)
 | Subset=>N.land g requested =? requested | Both a b=>eval g requested a && eval g requested b end.
Definition policy := Both Nonempty Subset.
Definition permits (g requested:N) := eval g requested policy.
Lemma mask_exact xs o : N.land (grants xs) (bit o) = if existsb (fun x=>bit x =? bit o) xs then bit o else 0.
Proof. induction xs as [|x xs IH];[destruct o;reflexivity|].
 cbn [grants existsb];rewrite N.land_lor_distr_l,IH. destruct x,o,(existsb _ xs);reflexivity. Qed.
Theorem operation_exact xs o : permits (grants xs) (bit o)=true <-> In o xs.
Proof. unfold permits,policy;cbn [eval]. rewrite mask_exact. assert (bit o<>0) as nz by (destruct o;discriminate).
 rewrite (proj2 (N.eqb_neq _ _) nz);simpl. destruct (existsb _ xs) eqn:E.
 - rewrite N.eqb_refl. apply existsb_exists in E as [x [I H]]. apply N.eqb_eq in H.
   assert (x=o) by (destruct x,o;cbn in H;congruence). subst;tauto.
 - assert (~In o xs) as I. { intro I. assert (existsb (fun x=>bit x =? bit o) xs=true) by (apply existsb_exists;exists o;split;[exact I|apply N.eqb_refl]);congruence. }
   destruct o;simpl;intuition discriminate. Qed.
Example save_has_no_link_or_unlink : permits (grants [ResizeOp;WriteOp;RenameOp]) (bit LinkOp)=false /\ permits (grants [ResizeOp;WriteOp;RenameOp]) (bit UnlinkOp)=false.
Proof. split;reflexivity. Qed.
(* The receiver uses the nonempty subset test after its independent peer,
   exact-root and open-handle checks. No request wire field supplies g. *)
Local Open Scope string_scope.
Fixpoint emit e : string := match e with Nonempty=>"requested.0 != 0" | Subset=>"(self.0 & requested.0) == requested.0"
 | Both a b=>emit a ++ " && " ++ emit b end.
Redirect "grant-contains" Eval vm_compute in emit policy.
