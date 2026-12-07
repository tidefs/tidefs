(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require NamespaceBarrier.
Require Import AttachmentPin.
Section Attachment.
Context {Tag Store:Type}.
Variables (id:list N) (n:N) (slots:N->option (@handle Tag))
 (tag:Tag) (eqt:forall x y:Tag,{x=y}+{x<>y}) (store:Store) (get:Store->nat->option pin).
Local Abbreviation admitted := (AttachmentPin.admitted id n slots tag eqt store get).
Variables (seal:RootHeader.octets->RootHeader.octets) (hash:Frame.hash_fn) (ctx:RootHeader.context) (size:N) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y})
 (rows:N->list(list N)->list(list N)->bool) (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (old:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation revision := (RootHeader.generation (RootCatalog.head tip)).
Definition edge d i v := CrashFileView.E d i revision (root_bytes v).
Local Abbreviation sync d := (NamespaceBarrier.barrier seal hash ctx size eqv rows eqp eqk eqc links old roots stamp cursor d).
(* Use the handle's dataset and inode just as LocalPool.sync_file does. Only
   the conclusion may substitute the caller's coordinates. No name needed. *)
Definition reply active after := match admitted active with Some(h,v)=>sync (dataset h) after (NamespaceBarrier.Pinned (edge (dataset h) (inode h) v) (cached v))|None=>None end.
Theorem acknowledged epoch weak active after g : RootHeader.sized ctx -> HandleSession.sessions epoch tag weak -> (forall h,slots n=Some h -> In (token h) weak) ->
 VolumeCut.version old<VolumeCut.version tip -> reply active after=Some g -> exists h v d es row,
 active=true /\ slots n=Some h /\ dataset h=id /\ inode h=n /\ HandleSession.birth (token h)=epoch /\ get store (HandleSession.serial (token h))=Some v /\
 after=Some d /\ g=BarrierView.stamp tip /\ RootImage.witnesses seal ctx size d (N.even (RootHeader.generation (RootCatalog.head old))) old tip /\
 RootCatalog.load hash d size ctx roots=Some es /\ Frontier.read_root hash d ctx size roots=Some cursor /\ Catalog.lookup id es=Some row /\ Catalog.tag row=PoolTrace.code PoolTrace.Filesystem /\ CrashFileView.open_view hash (RootCatalog.who ctx) size d (edge id n v)=Some(cached v).
Proof. intros Ctx Hist InSlots G;unfold reply;destruct (admitted active) as [[h v]|] eqn:E;try discriminate.
 apply selected in E as (W&S&D&I&T&V);apply (HandleSession.token_identity _ _ _ Hist _ (InSlots h S)) in T.
 rewrite D,I;intro R;eapply NamespaceBarrier.recovered_barrier in R;[|exact Ctx|exact G].
 destruct R as (d&es&row&A&B&Mirrors&L&F&C&K&_&View);exists h,v,d,es,row;auto 18. Qed.
End Attachment.
