(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require HeldBarrier TakeoverReceipt.
(* The member returns both fields. The block audit projects the generation;
   a projection is not a member receipt. No injectivity of digests is used. *)
Definition stamp (r:RootCatalog.record) := (RootHeader.generation (RootCatalog.head r),RootCatalog.stamp r).
Inductive fault := NotOwner | Sync | Graph | Target.
Section Medium.
Variables (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N)
 (rows:N->list(list N)->list(list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y})
 (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool)
 (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots) (digest:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots digest).
Local Abbreviation held d := (TakeoverReceipt.held_view hash d ctx size rows eqp eqk eqc links (VolumeCut.version tip) even p b x y old roots digest cursor).
Variable accept:Frame.disk->list Catalog.envelope->bool.
Definition run live after := HeldBarrier.run NotOwner (fun dv=>stamp (SelectedFile.source (snd dv))) live
 (match after with None=>inl Sync|Some d=>inr d end)
 (fun d=>match held d with None=>inl Graph|Some v=>inr (d,v) end)
 (fun dv=>if accept (fst dv) (SelectedFile.entries (snd dv)) then inr tt else inl Target).
Theorem exact live after s : run live after=(inr s,true) <-> live=true /\ s=stamp tip /\ exists d v,
 after=Some d /\ held d=Some v /\ accept d (SelectedFile.entries v)=true.
Proof. unfold run;rewrite HeldBarrier.receipt_exact;split.
 - intros (->&d&v&A&R&T&S);destruct after as [disk|];try discriminate;injection A as ->.
   destruct (held d) as [u|] eqn:H;try discriminate;injection R as <-;cbn in T,S.
   destruct (accept _ _) eqn:C;try discriminate;rewrite (TakeoverReceipt.held_source _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ H) in S.
   split;auto;split;auto;exists d,u;auto.
 - intros (->&->&d&v&->&H&C);split;[reflexivity|exists d,(d,v);rewrite H;cbn;rewrite C];repeat split;auto.
   now rewrite (TakeoverReceipt.held_source _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ H).
Qed.
Theorem wrong_digest live after g other : other<>RootCatalog.stamp tip -> run live after<>(inr (g,other),true).
Proof. intros Ne R;apply exact in R as (_&E&_);unfold stamp in E;congruence. Qed.
(* A cached receipt for the expected root is not an alternative when the
   observed pair is internally consistent but belongs to another history. *)
Theorem other_history live after other : TakeoverReceipt.mirror x y=Some other ->
 RootCatalog.stamp other<>digest -> forall s,run live after<>(inr s,true).
Proof. intros M Ne s R;apply exact in R as (_&_&d&v&_&H&_).
 apply TakeoverReceipt.held_mirrors in H as [_ T];rewrite M in T;injection T as ->;apply Ne;reflexivity. Qed.
End Medium.
