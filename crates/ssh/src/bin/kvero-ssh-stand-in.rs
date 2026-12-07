//! The stand-in for `ssh` and other programs in this crate's tests on Windows, where a test
//! cannot write a shell script to run instead (`kvero_ssh::testing::fake_program`).

fn main() {
    kvero_ssh::testing::run_stand_in()
}
