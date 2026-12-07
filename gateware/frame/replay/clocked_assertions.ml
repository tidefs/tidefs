(* SPDX-License-Identifier: GPL-2.0-only WITH Linux-syscall-note *)
let required = List.sort String.compare [
  "engine_payload_0"; "engine_payload_4032"; "engine_bad_last_padding";
  "engine_last_payload_byte_changed"; "verify_payload_4032";
  "verify_bad_dataset"; "verify_bad_last_padding"; "verify_wrong_digest_31";
  "verify_bad_expected_len_4033";
]

let () =
  let results = List.map (fun (name, success) ->
    String.of_seq (List.to_seq name), success) Scheduled_replays.scheduled_replays in
  if List.sort String.compare (List.map fst results) <> required then
    failwith "missing, additional or duplicate scheduled replay";
  List.iter (fun (name, success) ->
    if not success then failwith ("scheduled replay failed: " ^ name);
    Printf.printf "PASSED extracted Kôika replay %s\n%!" name) results
