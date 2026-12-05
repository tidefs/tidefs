(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith Bool.Bool.
Require Exchange MoveReceipt.
Import ListNotations.
Section Request.
Variables (mode:Rename.mode) (src dst id:list N) (cached:MoveReceipt.object).
Local Abbreviation n := (MoveReceipt.ino cached).
Local Abbreviation names p := (FileBirth.names (FileBirth.ds p)).
Definition keep p := match Exchange.key src (names p),Exchange.key dst (names p) with
 |Some a,Some b=>match Rename.plan mode (Rename.classify N.eq_dec a (Some b)) with
 |Rename.Keep=>(a=?n)%N|_=>false end|_,_=>false end.
Lemma admitted p : keep p=true -> Exchange.key src (names p)=Some n /\ Exchange.key dst (names p)=Some n /\ Rename.allowed mode n (Some n) Rename.Keep.
Proof. unfold keep;destruct (Exchange.key src _) as [a|],(Exchange.key dst _) as [b|];try discriminate;unfold Rename.classify;destruct (N.eq_dec a b);destruct mode;cbn;try discriminate;intro E;apply N.eqb_eq in E;subst;repeat split;auto;constructor;discriminate. Qed.
Lemma no_replace p : mode=Rename.NoReplace -> keep p=false.
Proof. intro M;destruct (keep p) eqn:E;auto;apply admitted in E as (_&_&F);rewrite M in F;inversion F;congruence. Qed.
Lemma same_file p : keep p=true -> FileBirth.lookup id src p=FileBirth.lookup id dst p.
Proof. intro H;apply admitted in H as [S [D _]];apply Exchange.same_edge;congruence. Qed.
Theorem unchanged p : keep p=true -> Rename.stage (list_eq_dec N.eq_dec) (Rename.plan mode (Rename.classify N.eq_dec n (Exchange.key dst (names p)))) (fun q=>Exchange.key q (names p)) src dst=(fun q=>Exchange.key q (names p)).
Proof. intro H;apply admitted in H as [_ [D A]];apply (Rename.plan_exact N.eq_dec) in A;rewrite D,A;reflexivity. Qed.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqv:forall x y:CrashFileView.view,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (prior:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
(* The successor here is the tip ALREADY held by the writer; no third record is produced. *)
Local Abbreviation tip := (TakeoverReceipt.successor prior roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation owned := (TakeoverReceipt.owner hash disk ctx size LinkedRows.gate eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y prior roots stamp cursor).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation get := (MoveReceipt.read hash disk ctx size id eqp eqv).
Local Abbreviation observed := (MoveReceipt.observed hash disk ctx size eqp eqv).
Definition review := match owned,part with Some _,Some fs=>if keep fs then get src fs cached else None|_,_=>None end.
Theorem confirmed bytes : review=Some bytes -> exists es fs e,owned=Some es /\ part=Some fs /\ keep fs=true /\ FileBirth.lookup id src fs=Some e /\ FileBirth.lookup id dst fs=Some e /\ CrashFileView.inode e=n /\ observed cached e=true /\ FileEditBytes.whole hash disk ctx size e=Some bytes.
Proof. unfold review;destruct owned as [es|] eqn:O,part as [f|] eqn:F;try discriminate;destruct (keep f) eqn:K;try discriminate;intro R;apply MoveReceipt.read_exact in R as (e&S&N&V&W);exists es,f,e;repeat split;auto;rewrite <-(same_file _ K);exact S. Qed.
Theorem wrong_alias : (forall f,part=Some f -> Exchange.key dst (names f)<>Some n) -> review=None.
Proof. intro Bad;destruct review eqn:R;auto;apply confirmed in R as (_&f&_&_&F&K&_);apply admitted in K as (_&D&_);exfalso;exact (Bad f F D). Qed.
Theorem acknowledged bytes : VolumeCut.version prior<VolumeCut.version tip -> review=Some bytes -> TakeoverReceipt.mirror p b=Some prior /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v e,SelectedFile.recover hash disk ctx size valid [prior;tip]=Some v /\ SelectedFile.source v=tip /\ SelectedFile.edge hash disk ctx size v id src=Some e /\ SelectedFile.edge hash disk ctx size v id dst=Some e /\ CrashFileView.inode e=n /\ observed cached e=true /\ forall name off count,name=src \/ name=dst -> SelectedFile.read hash disk ctx size valid [prior;tip] (RootHeader.generation (RootCatalog.head tip)) id name off count=Some(SparseRead.slice off count bytes).
Proof. intros G R;apply confirmed in R as (es&f&e&O&F&_&S&D&N&V&W);pose proof O as L;apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (Cat&Fr&_);apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&R&Source&_&_&_&->);assert (A:SelectedFile.edge hash disk ctx size v id src=Some e) by (rewrite (FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat F);exact S);assert (B:SelectedFile.edge hash disk ctx size v id dst=Some e) by (rewrite (FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat F);exact D);repeat split;auto;exists v,e;repeat split;auto;intros q off count [E|E];subst q;unfold SelectedFile.read;rewrite R,Source,N.leb_refl;rewrite A || rewrite B;now apply FileEditBytes.whole_range. Qed.
End Request.
