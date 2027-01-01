# Test-only programs that put the Qt build behind the formats in ../README.md.
# A project of its own, so scout's build doesn't know about them:
#   cmake -S tools/parity/qt -B build-parity -G Ninja && cmake --build build-parity --target qtkeys qtfileops
cmake_minimum_required(VERSION 3.24)
project(scout-parity LANGUAGES CXX)

set(CMAKE_CXX_STANDARD 20)
set(CMAKE_CXX_STANDARD_REQUIRED ON)

add_subdirectory(../../.. scout EXCLUDE_FROM_ALL)
find_package(Qt6 REQUIRED COMPONENTS Test)

add_executable(qtkeys qtkeys.cpp)
target_link_libraries(qtkeys PRIVATE scoutcore Qt6::Test)
add_executable(qtfileops qtfileops.cpp)
target_link_libraries(qtfileops PRIVATE scoutcore)
foreach(program qtkeys qtfileops)
  target_compile_options(${program} PRIVATE -Wall -Wextra)
endforeach()
target_compile_definitions(qtkeys PRIVATE SCOUT_QT_PLUGINS="$ENV{QT_PLUGIN_PATH}")
