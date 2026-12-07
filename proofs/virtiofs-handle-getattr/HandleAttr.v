(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import NArith List Bool Lia Strings.String.
From TideGuest Require Import FileAttr Handles.
Local Open Scope N_scope.
(* Regular files only. A flagged handle is authoritative for lifetime, not
   authorization. Credits cannot rescue a stale or mismatched handle. *)
Inductive route := UseHandle | UseOriginal.
Definition target flags := if flags=?1 then UseHandle else UseOriginal.
Definition by_handle (owner held:bool) : option N :=
 if owner then if held then None else Some 9 else Some 13.
Definition status owner flags id fh credits handles := match target flags with
 | UseHandle=>by_handle owner (match_node (find fh handles) id)
 | UseOriginal=>FileAttr.gate owner flags id credits end.
Theorem handle_exact owner id fh credits handles : status owner 1 id fh credits handles=None <->
 owner=true /\ find fh handles=Some id.
Proof.
 change (by_handle owner (match_node (find fh handles) id)=None <-> owner=true /\ find fh handles=Some id).
 rewrite <- release_match_exact. destruct owner,(match_node (find fh handles) id);cbn;intuition congruence.
Qed.
Theorem inode_exact owner id fh credits handles : status owner 0 id fh credits handles=None <->
 owner=true /\ id<>0 /\ Credits.count credits id>0.
Proof. change (FileAttr.gate owner 0 id credits=None <-> owner=true /\ id<>0 /\ Credits.count credits id>0);rewrite FileAttr.observe_exact;tauto. Qed.
Theorem no_credit_fallback id fh credits handles : find fh handles=None -> status true 1 id fh credits handles=Some 9.
Proof. intro H;unfold status;rewrite H;reflexivity. Qed.
Theorem released_handle id fh cs hs : status true 1 id fh cs (remove fh hs)=Some 9.
Proof. apply no_credit_fallback,removed. Qed.
Theorem forget_independent o n h cs cs' hs : status o 1 n h cs hs=status o 1 n h cs' hs.
Proof. reflexivity. Qed.
Theorem unknown_flags o f n h cs hs : f<>0 -> f<>1 -> status o f n h cs hs<>None.
Proof. intros Z O;unfold status,target;rewrite (proj2 (N.eqb_neq _ _) O);intro H;apply FileAttr.observe_exact in H;tauto. Qed.
Open Scope string_scope.
Definition code (e:option N) := match e with None=>"None"|Some 9=>"Some(9)"|_=>"Some(13)" end.
Definition expr r := match r with UseOriginal=>"include!(""file-stat-gate.inc"")"|UseHandle=>
 "if request_owner != owner { "++code(by_handle false false)++" } else if !handles.holds(node, fh) { "++code(by_handle true false)++" } else { "++code(by_handle true true)++" }" end.
Set Printing Width 1000.
Redirect "handle-stat-gate" Eval vm_compute in ("match flags { 1 => { "++expr(target 1)++" }, _ => "++expr(target 0)++" }").
