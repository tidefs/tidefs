(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List NArith.NArith.
Require RenameRust RenameKeep.
Import ListNotations.
(* ENOENT has two distinct causes; EEXIST also carries both identities so
   a different occupied destination cannot accidentally confirm a stale hit. *)
Inductive reason := NoSource | NoTarget (source:N) | Occupied (source target:N).
Definition same (x y:reason) : {x=y}+{x<>y}. Proof. decide equality;apply N.eq_dec. Defined.
Definition classify mode (s t:option N) := match s with None=>Some NoSource|Some i=>
 match RenameRust.eval N.eq_dec RenameRust.compiled mode i t,t with Rename.Missing,None=>Some(NoTarget i)
 |Rename.Exists,Some j=>Some(Occupied i j)|_,_=>None end end.
(* Residual target with one instruction per compiled action; the renderer
   below uses these same instructions rather than a second errno table. *)
Inductive instruction := NeedVacant | NeedOccupied | NotRefused.
Definition lower a := match a with Rename.Missing=>NeedVacant|Rename.Exists=>NeedOccupied|_=>NotRefused end.
Definition run op (i:N) (t:option N) := match op,t with NeedVacant,None=>Some(NoTarget i)
 |NeedOccupied,Some j=>Some(Occupied i j)|_,_=>None end.
Theorem lowered_exact mode i t : run (lower (RenameRust.eval N.eq_dec RenameRust.compiled mode i t)) i t=classify mode (Some i) t.
Proof. unfold classify;destruct (RenameRust.eval _ _ _ _ _),t;reflexivity. Qed.
Definition justified mode (s t:option N) why := match why with NoSource=>s=None
 |NoTarget i=>s=Some i /\ mode=Rename.Exchange /\ t=None
 |Occupied i j=>s=Some i /\ mode=Rename.NoReplace /\ t=Some j end.
Theorem classify_exact m s t r : classify m s t=Some r <-> justified m s t r.
Proof. destruct s as [i|],t as [j|],m,r;unfold classify,justified;cbn [RenameRust.eval RenameRust.compiled RenameRust.compile_row Rename.plan RenameRust.replace RenameRust.noreplace RenameRust.exchange RenameRust.equal RenameRust.different RenameRust.none];try destruct (N.eq_dec i j);intuition congruence. Qed.
Definition compare expected actual := match actual with Some r=>if same expected r then Some r else None|None=>None end.
Lemma compare_exact expected actual r : compare expected actual=Some r <-> expected=r /\ actual=Some r.
Proof. unfold compare;destruct actual as [a|];try destruct (same expected a);intuition congruence. Qed.
Section Medium.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N) (id src dst:list N) (mode:Rename.mode)
 (eqp:forall x y:FilesystemTrace.placement,{x=y}+{x<>y}) (eqk:forall x y:Frame.key,{x=y}+{x<>y}) (eqc:forall x y:list N*nat,{x=y}+{x<>y})
 (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool) (even:bool) (p b x y:RootCatalog.slot) (prior:RootCatalog.record) (roots:RootReferences.roots) (stamp:RootHeader.octets) (cursor:N).
Local Abbreviation tip := (TakeoverReceipt.successor prior roots stamp).
Local Abbreviation valid := (PoolTrace.validate hash disk ctx size LinkedRows.gate eqp eqk eqc).
Local Abbreviation owned := (TakeoverReceipt.owner hash disk ctx size LinkedRows.gate eqp eqk eqc (fun _=>true) links (VolumeCut.version tip) even p b x y prior roots stamp cursor).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation inode f name := (option_map CrashFileView.inode (FileBirth.lookup id name f)).
Definition review expected := match owned,part with Some _,Some f=>compare expected (classify mode (inode f src) (inode f dst))|_,_=>None end.
Theorem confirmed expected r : review expected=Some r <-> expected=r /\ exists es f,owned=Some es /\ part=Some f /\ justified mode (inode f src) (inode f dst) r.
Proof. unfold review;destruct owned as [es|],part as [f|];split;try discriminate;try (intros (_&?&?&A&B&_);congruence).
 - intro C;apply compare_exact in C as (E&C);apply classify_exact in C;split;auto;exists es,f;auto.
 - intros (E&es'&f'&_&F&J);injection F as <-;apply compare_exact;split;auto;now apply classify_exact. Qed.
Theorem acknowledged expected r : VolumeCut.version prior<VolumeCut.version tip -> review expected=Some r -> expected=r /\ TakeoverReceipt.mirror p b=Some prior /\ TakeoverReceipt.mirror x y=Some tip /\ Frontier.read_root hash disk ctx size roots=Some cursor /\ exists v,SelectedFile.recover hash disk ctx size valid [prior;tip]=Some v /\ SelectedFile.source v=tip /\ justified mode (option_map CrashFileView.inode (SelectedFile.edge hash disk ctx size v id src)) (option_map CrashFileView.inode (SelectedFile.edge hash disk ctx size v id dst)) r.
Proof. intros G R;apply confirmed in R as (E&es&f&O&F&J);pose proof O as L;apply (TakeoverReceipt.owner_graph _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in L as (Cat&Fr&_);apply (TakeoverReceipt.owner_exact _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in O as (P&Q&_&R);apply TakeoverGraph.reviewed_catalog in R as (v&R&Source&_&_&_&->);repeat split;auto;exists v;repeat split;auto;rewrite !(FileBirth.resolved _ _ _ _ _ _ _ _ _ Source Cat F);exact J. Qed.
Theorem stale_no_refusal expected : (forall f,part=Some f -> ~justified mode (inode f src) (inode f dst) expected) -> review expected=None.
Proof. intro H;destruct (review _) as [r|] eqn:R;auto;apply confirmed in R as (->&es&f&_&F&J);exfalso;exact(H _ F J). Qed.
End Medium.
