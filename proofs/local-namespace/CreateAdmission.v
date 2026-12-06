(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
From Stdlib Require Import Lists.List Arith.PeanoNat NArith.NArith Bool.Bool Lia.
Require DirectoryObservation HandleSerial.
Import ListNotations.
Definition binding := (N*nat)%type.
Inductive reason := Invalid | Occupied (n:N) | TableFull | NoSerial.
Inductive decision := Refuse (r:reason) | Reserve (h:nat) (kept:list binding).
(* Disk gate before resource planning; a successful answer may go on to reserve
   session resources but does not publish or mutate a handle table. *)
Definition gate (found:option N) (full:bool) := match found with
 | Some k=>Some (Occupied k) | None=>if full then Some TableFull else None end.
Section Gate.
Variables (hash:Frame.hash_fn) (disk:Frame.disk) (ctx:RootHeader.context) (size:N)
 (id name:list N) (links:RetainedSelection.descriptor->RetainedSelection.descriptor->bool)
 (even:bool) (p b x y:RootCatalog.slot) (old:RootCatalog.record) (roots:RootReferences.roots)
 (stamp:RootHeader.octets) (cached:list FileBirth.binding) (active:list binding)
 (cap bound last name_limit inode_limit:nat) (lookup opened:N->bool).
Local Abbreviation tip := (TakeoverReceipt.successor old roots stamp).
Local Abbreviation part := (FileBirth.part_at hash disk ctx size id tip).
Local Abbreviation names := (DirectoryObservation.read_names hash disk ctx size id links even p b x y old roots stamp cached).
Local Abbreviation answer ns := (DirectoryObservation.answer name ns).
Definition named ns (n:N) := existsb (fun z:FileBirth.binding=>(snd z=?n)%N) ns.
Definition keep ns (v:binding) := let n:=fst v in PinSweep.protect (named ns n) (lookup n) (opened n).
Definition predicate ns v := if cap <=? length active then keep ns v else true.
Definition kept ns := filter (predicate ns) active.
Definition prepare ns f := match answer ns with Some n=>Refuse (Occupied n) |None=>
 if (name_limit <=? length ns) || (inode_limit <=? length (FileBirth.ir f)) then Refuse TableFull else
 let live:=kept ns in match HandleSerial.select cap bound (length live) last with None=>Refuse NoSerial | Some h=>Reserve h live end end.
Lemma gate_refines_prepare ns f : prepare ns f =
 match gate (answer ns) ((name_limit <=? length ns) || (inode_limit <=? length (FileBirth.ir f))) with
 | Some why => Refuse why | None => let live:=kept ns in match HandleSerial.select cap bound (length live) last with None=>Refuse NoSerial | Some h=>Reserve h live end end.
Proof. unfold gate,prepare;destruct (answer ns);[reflexivity|].
 destruct ((name_limit <=? length ns) || (inode_limit <=? length (FileBirth.ir f)));reflexivity. Qed.
Definition review := match names,part with Some ns,Some f=>prepare ns f |_,_=>Refuse Invalid end.
(* Only a fully acknowledged creation installs the plan. This bit describes the handle reply, not disk rollback after failed acknowledgement. *)
Definition finish (d:decision) (acknowledged:bool) (birth:N) := match d,acknowledged with
 |Reserve h ks,true=>(h,(birth,h)::ks)|_,_=>(last,active) end.
Theorem refused_stutters why pub birth : finish (Refuse why) pub birth=(last,active).
Proof. reflexivity. Qed.
Theorem not_acknowledged d birth : finish d false birth=(last,active).
Proof. destruct d;reflexivity. Qed.
Theorem mirrored_names ns f : VolumeCut.version old<VolumeCut.version tip -> names=Some ns -> part=Some f -> cached=ns /\ ns=DirectoryObservation.bindings f /\ answer ns=option_map CrashFileView.inode (FileBirth.lookup id name f).
Proof. intros G R F;apply (DirectoryObservation.listed _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ _ G) in R as (_&_&_&C&g&K&B&A);rewrite F in K;injection K as <-;auto. Qed.
Theorem collision_first ns f n : names=Some ns -> part=Some f -> answer ns=Some n -> review=Refuse (Occupied n).
Proof. intros N F A;unfold review,prepare;now rewrite N,F,A. Qed.
Theorem collision_published n : VolumeCut.version old<VolumeCut.version tip -> review=Refuse(Occupied n) -> exists f e,part=Some f /\ FileBirth.lookup id name f=Some e /\ CrashFileView.inode e=n.
Proof. intros G;unfold review,prepare;destruct names as [ns|] eqn:N,part as [f|] eqn:F;try discriminate;destruct (answer ns) as [k|] eqn:E;[|destruct (_ || _);try discriminate;destruct (HandleSerial.select _ _ _ _);discriminate];intros [= <-];pose proof (mirrored_names _ _ G N F) as (_&_&A);rewrite E in A;destruct (FileBirth.lookup id name f) as [e|] eqn:K;try discriminate;injection A as I;exists f,e;auto. Qed.
Theorem bad_metadata : part=None -> review=Refuse Invalid.
Proof. intro F;unfold review;rewrite F;destruct names;reflexivity. Qed.
Theorem kept_exact ns n h : In (n,h) (kept ns) <-> In (n,h) active /\ (length active<cap \/ named ns n=true \/ lookup n=true \/ opened n=true).
Proof. unfold kept,predicate,keep;rewrite filter_In;cbn [fst];destruct (cap <=? length active) eqn:B;[apply Nat.leb_le in B;rewrite PinSweep.protect_exact;intuition lia|apply Nat.leb_gt in B;tauto]. Qed.
Theorem serial_refusal : review=Refuse NoSerial -> exists ns f,names=Some ns /\ part=Some f /\ answer ns=None /\ length ns<name_limit /\ length (FileBirth.ir f)<inode_limit /\ (cap<=length (kept ns) \/ bound<=last).
Proof. unfold review,prepare;destruct names as [ns|],part as [f|];try discriminate;destruct (answer ns) eqn:A;try discriminate;destruct (_ || _) eqn:B;try discriminate;apply orb_false_iff in B as [L I];apply Nat.leb_gt in L,I;destruct (HandleSerial.select _ _ _ _) eqn:S;try discriminate;apply HandleSerial.serial_refused in S;intros _;exists ns,f;repeat split;auto. Qed.
Theorem reservation h ks : review=Reserve h ks -> exists ns f,names=Some ns /\ part=Some f /\ answer ns=None /\ length ns<name_limit /\ length (FileBirth.ir f)<inode_limit /\ ks=kept ns /\ length ks<cap /\ last<bound /\ h=S last.
Proof. unfold review,prepare;destruct names as [ns|],part as [f|];try discriminate;destruct (answer ns) eqn:A;try discriminate;destruct (_ || _) eqn:B;try discriminate;apply orb_false_iff in B as [L I];apply Nat.leb_gt in L,I;destruct (HandleSerial.select _ _ _ _) eqn:S0;try discriminate;intros [= <- <-];apply HandleSerial.serial_exact in S0 as [C [M E]];exists ns,f;repeat split;auto. Qed.
Theorem issuance h ks birth issued : HandleSerial.session cap bound last active issued -> review=Reserve h ks -> HandleSerial.session cap bound h ((birth,h)::ks) ((birth,h)::issued).
Proof. intros Hist R;apply reservation in R as (ns&f&_&_&_&_&_&->&C&M&E);apply HandleSerial.Issue with (last:=last);[apply HandleSerial.Retire;exact Hist|apply HandleSerial.serial_exact;auto]. Qed.
End Gate.
(* Implementation keeps a list of removals, not a copied set of live handles.
   No serial or placement is removed during planning. *)
Definition retirees {A} (keep:A->bool) xs := filter (fun x=>negb (keep x)) xs.
Lemma count_after_plan {A} (keep:A->bool) xs : length xs - length (retirees keep xs) = length (filter keep xs).
Proof. assert (H:length xs=length (retirees keep xs)+length (filter keep xs)).
 { induction xs as [|x xs IH];cbn;auto;unfold retirees in *;cbn;destruct (keep x);cbn;lia. } lia. Qed.
Lemma drop_exact {A} (keep:A->bool) xs x : In x (retirees keep xs) <-> In x xs /\ keep x=false.
Proof. unfold retirees;rewrite filter_In,negb_true_iff;tauto. Qed.
