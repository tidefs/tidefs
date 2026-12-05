(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Bool.Bool NArith.NArith Arith.PeanoNat Lia.
Require RootPublication WriterSchedule RepairReview PredecessorCut GenesisScan VolumeCut TakeoverGraph RootCatalog SelectedFile Frontier Frame RootHeader PoolTrace FilesystemTrace Catalog.
Import ListNotations.
Inductive op := Repair (tip:bool) (cmd:RootPublication.copy*WriterSchedule.effect) | AppendAllocator.
Definition edits o := match o with Repair _ (_,WriterSchedule.Write) | AppendAllocator=>true|_=>false end.
Definition script tip plan := match plan with RepairReview.Refuse=>None|RepairReview.Already=>Some []|RepairReview.Restore d=>Some(map (Repair tip) (RepairReview.program d)) end.
Definition did_repair plan := match plan with RepairReview.Restore _=>true|_=>false end.
Lemma repair_report tip p xs : script tip p=Some xs -> existsb edits xs=did_repair p.
Proof. destruct p as [| |[]];cbn [script];try discriminate;intros [= <-];reflexivity. Qed.
Definition either {B} (join:B->B->B) (repair append:B) := join repair append.
Definition prepare tip prior append := match script true tip,script false (PredecessorCut.protect prior) with Some t,Some p=>Some(t++p++if append:bool then [AppendAllocator] else [])|_,_=>None end.
Definition repeat_walk tip prior append := either orb (either orb (did_repair tip) (did_repair (PredecessorCut.protect prior))) append.
Theorem tracks_all_writes tip prior append xs : prepare tip prior append=Some xs -> repeat_walk tip prior append=existsb edits xs.
Proof. unfold prepare,repeat_walk,either;destruct (script true tip) as [t|] eqn:T,(script false (PredecessorCut.protect prior)) as [p|] eqn:P;try discriminate;intros [= <-];rewrite !existsb_app,(repair_report _ _ _ T),(repair_report _ _ _ P);destruct (did_repair tip),(did_repair (PredecessorCut.protect prior)),append;reflexivity. Qed.
Section Execution.
Context {M A R:Type} (step:op->M->option M).
(* Read/flush acknowledgements cannot by themselves mutate the held logical
   image. Writes may change arbitrary sectors; failures yield no permit. *)
Hypothesis stable : forall cmd m m',edits cmd=false -> step cmd m=Some m' -> m'=m.
Fixpoint run m xs := match xs with []=>Some m|x::rest=>match step x m with None=>None|Some next=>run next rest end end.
Lemma no_write_stable xs m out : existsb edits xs=false -> run m xs=Some out -> out=m.
Proof. revert m out;induction xs as [|x xs IH];intros m out;cbn [run existsb];[congruence|rewrite Bool.orb_false_iff;intros (X&Y);destruct (step x m) as [m'|] eqn:S;try discriminate;apply stable in S;auto;subst;apply IH;auto]. Qed.
Variable graph:M->option A.
(* Final publication and the independent post-publication receipt deliberately
   use the live medium, never the evidence skipped by this optimization. *)
Variable publish_and_recover:M->option R.
Definition gate trusted clean m := if trusted && clean then publish_and_recover m else match graph m with None=>None|Some _=>publish_and_recover m end.
Definition pipeline optimize tip prior append m := match graph m,prepare tip prior append with Some _,Some xs=>match run m xs with None=>None|Some out=>gate optimize (negb (repeat_walk tip prior append)) out end|_,_=>None end.
Theorem same_owner_result tip prior append m : pipeline true tip prior append m=pipeline false tip prior append m.
Proof. unfold pipeline;destruct (graph m) eqn:G,(prepare tip prior append) as [xs|] eqn:P;auto;destruct (run m xs) as [out|] eqn:E;auto.
 unfold gate;destruct (repeat_walk tip prior append) eqn:D;[reflexivity|]. rewrite (tracks_all_writes _ _ _ _ P) in D;apply (no_write_stable _ _ _ D) in E;subst out;cbn;now rewrite G. Qed.
Theorem failed_preparation tip prior append m xs optimize : prepare tip prior append=Some xs -> run m xs=None -> pipeline optimize tip prior append m=None.
Proof. intros P Rn;unfold pipeline;rewrite P,Rn;destruct (graph m);reflexivity. Qed.
End Execution.
(* The cached admission is not a trusted Boolean: derive the full graph gate
   from the initial scan, its exact allocator read, and the admitted entries. *)
Section Evidence.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (c:RootHeader.context) (size:N)
 (rows:N->list (list N)->list (list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y}) (admit:list Catalog.envelope->bool).
Theorem admission_is_review rs v first : SelectedFile.recover hash disk c size (PoolTrace.validate hash disk c size rows eqp eqk eqc) rs=Some v ->
 Frontier.read_root hash disk c size (RootCatalog.roots (SelectedFile.source v))=Some first -> admit (SelectedFile.entries v)=true ->
 TakeoverGraph.review hash disk c size rows eqp eqk eqc admit (SelectedFile.source v) (PredecessorCut.previous rs) first rs=Some (SelectedFile.entries v).
Proof. intros R F A;apply TakeoverGraph.reviewed_catalog;exists v;repeat split;auto. Qed.
End Evidence.
Lemma raised_floor links floor ep eb op ob pre tip : GenesisScan.scan links floor ep eb op ob=GenesisScan.Retained (pre++[tip]) ->
 GenesisScan.scan links (VolumeCut.version tip) ep eb op ob=GenesisScan.Retained (pre++[tip]).
Proof. unfold GenesisScan.scan;destruct (RootCatalog.retain RootSector.token ep eb) as [even|],(RootCatalog.retain RootSector.token op ob) as [odd|];try discriminate;remember (GenesisScan.order VolumeCut.version (even++odd)) as sorted.
 destruct (rev sorted) as [|z zs] eqn:Rev;apply (f_equal (@rev _)) in Rev;rewrite rev_involutive in Rev;rewrite Rev;cbn [rev];[discriminate|]. rewrite !GenesisScan.finish_retained;intros (Eq&F&N&G&C);assert (tip=z) by (eapply app_inj_tail;exact Eq);subst z;auto. Qed.
