(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool Arith.PeanoNat Lia.
Require PinSweep.
Import ListNotations.
(* Reference observations are sampled in the reservation; installation never
   asks a caller whether a handle has become reclaimable a second time. *)
Definition retirees {A} (keep:A->bool) xs:=filter (fun x=>negb (keep x)) xs.
Lemma count_after_plan {A} (keep:A->bool) xs : length xs - length (retirees keep xs)=length (filter keep xs).
Proof. assert (H:length xs=length (retirees keep xs)+length (filter keep xs)).
 { unfold retirees;induction xs as [|x xs IH];simpl;[lia|];destruct (keep x);simpl;lia. } lia. Qed.
Lemma drop_exact {A} (keep:A->bool) xs x : In x (retirees keep xs) <-> In x xs /\ keep x=false.
Proof. unfold retirees;rewrite filter_In,negb_true_iff;tauto. Qed.
Section Install.
Context {I H Store:Type} (erase:Store->H->Store) (linked lookup opened:I->bool).
Definition keep (r:I*H):=PinSweep.needed linked lookup opened (fst r).
Definition clear (t:Store) (rs:list(I*H)):=fold_left (fun s r=>erase s (snd r)) rs t.
(* The stable list order represents map iteration. A planned retirement removes
   its inode slot and the associated serial. Retention and deletion implement
   the very same sweep as the original eager code, but only on success. *)
Lemma sweep_planned rows t : PinSweep.sweep erase linked lookup opened rows t=
 (filter keep rows, clear t (retirees keep rows)).
Proof. revert t;induction rows as [|[i h] xs IH];intro t;[reflexivity|].
 cbn [PinSweep.sweep filter retirees clear fold_left snd];unfold keep in *;cbn [fst].
 destruct (PinSweep.needed linked lookup opened i);cbn [negb fold_left snd];rewrite IH;reflexivity. Qed.
Definition apply_birth (birth:option(I*H)) rows t (issue:Store->H->Store):=
 match birth with None=>(rows,t)|Some(i,h)=>((i,h)::filter keep rows,issue (clear t (retirees keep rows)) h) end.
Theorem refused rows t issue : apply_birth None rows t issue=(rows,t).
Proof. reflexivity. Qed.
Theorem acknowledged rows t issue i h : apply_birth (Some(i,h)) rows t issue=
 let '(ks,s):=PinSweep.sweep erase linked lookup opened rows t in ((i,h)::ks,issue s h).
Proof. rewrite sweep_planned;reflexivity. Qed.
End Install.
Section Rows.
Context {I H:Type} (eqi:forall a b:I,{a=b}+{a<>b}) (keep:I->bool).
Definition erase_inode i:=filter (fun r:I*H=>if eqi (fst r) i then false else true).
Definition left_after (planned rows:list(I*H)):=fold_left (fun left r=>erase_inode (fst r) left) planned rows.
Lemma erased planned rows i h : In (i,h) (left_after planned rows) <-> In (i,h) rows /\ ~ In i (map fst planned).
Proof. revert rows;induction planned as [|[k v] xs IH];intro rows;cbn [left_after fold_left map fst In];[tauto|]. change (In (i,h) (left_after xs (erase_inode k rows)) <-> In (i,h) rows /\ ~ (k=i \/ In i (map fst xs)));rewrite IH;unfold erase_inode;rewrite filter_In;cbn [fst];destruct (eqi i k);intuition congruence. Qed.
Theorem installed_rows rows i h : In (i,h) (left_after (retirees (fun r=>keep(fst r)) rows) rows) <-> In (i,h) rows /\ keep i=true.
Proof. rewrite erased;split.
 - intros [R N];split;auto. destruct (keep i) eqn:E;auto. exfalso;apply N;apply in_map_iff;exists (i,h);split;[reflexivity|];apply drop_exact;auto.
 - intros [R K];split;auto;intro D;apply in_map_iff in D as [[j v] [E J]];simpl in E;subst j;apply drop_exact in J as [_ F];simpl in F;congruence. Qed.
End Rows.
